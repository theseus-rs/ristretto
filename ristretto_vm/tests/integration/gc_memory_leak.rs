#![expect(
    clippy::expect_used,
    clippy::panic_in_result_fn,
    reason = "memory leak integration test uses assertions and UTF-8 output setup expects"
)]

use super::common;
use ristretto_classloader::{
    ALL_LTS_VERSIONS, DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION,
    JAVA_21_VERSION, JAVA_25_VERSION, Reference, Value,
};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::Mutex;

/// Creates a VM for `java_version`, runs `HelloWorld`, and drops the VM.
async fn run_hello_world_vm_version(java_version: &str) -> Result<()> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_jar_path = cargo_manifest
        .join("..")
        .join("classes")
        .join("classes.jar");
    let class_path = ClassPath::from(&[classes_jar_path]);
    let stdout_buffer = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));

    let configuration = ConfigurationBuilder::new()
        .class_path(class_path.clone())
        .main_class("HelloWorld")
        .java_version(java_version)
        .stdout(stdout_buffer.clone())
        .build()?;
    let vm = VM::new(configuration).await?;
    let parameters = vec!["world!"];

    let result = vm.invoke_main(&parameters).await?;
    assert!(result.is_none());

    let output = stdout_buffer.lock().await;
    let output_bytes = output.get_ref();
    let output_str = String::from_utf8(output_bytes.clone()).expect("Invalid UTF-8 output");
    assert_eq!(output_str.trim(), "Hello world!");

    drop(vm);
    Ok(())
}

/// Verifies that creating, running, and dropping VMs 10 times does not leak memory.
/// Uses process RSS to check that memory growth stays bounded.
#[tokio::test]
async fn test_vm_create_run_drop_no_memory_leak() -> Result<()> {
    // Warm up: create and drop VMs to establish baseline allocations
    // (JIT caches, class metadata caches, allocator pre-allocation, etc.)
    for _ in 0..3 {
        run_hello_world_vm_version(DEFAULT_JAVA_VERSION).await?;
    }

    // Measure baseline memory after warm-up
    let baseline_rss = get_rss_bytes();

    // Create, run, and drop 10 VMs
    for _ in 0..10 {
        run_hello_world_vm_version(DEFAULT_JAVA_VERSION).await?;
    }

    let final_rss = get_rss_bytes();
    let total_growth = final_rss.saturating_sub(baseline_rss);

    assert!(
        total_growth < 192 * 1024 * 1024,
        "total RSS growth of {} MiB after 10 iterations exceeds 192 MiB; possible memory leak",
        total_growth / (1024 * 1024)
    );

    Ok(())
}

/// Verifies VM create/run/drop memory hygiene across every supported Java LTS release (8, 11, 17,
/// 21, and 25).
#[tokio::test]
async fn test_vm_create_run_drop_all_lts_no_memory_leak() -> Result<()> {
    // Warm up every LTS runtime so one-time JDK jimage/rt.jar caches are established.
    for &version in ALL_LTS_VERSIONS {
        run_hello_world_vm_version(version).await?;
    }
    let baseline_rss = get_rss_bytes();

    for _ in 0..2 {
        for &version in ALL_LTS_VERSIONS {
            run_hello_world_vm_version(version).await?;
        }
    }

    let final_rss = get_rss_bytes();
    let total_growth = final_rss.saturating_sub(baseline_rss);
    assert!(
        total_growth < 192 * 1024 * 1024,
        "multi-LTS VM RSS growth of {} MiB after 10 iterations exceeds 192 MiB",
        total_growth / (1024 * 1024)
    );
    Ok(())
}

/// Verifies that repeated hidden-class (Java 17+) / ephemeral-classloader (Java 8/11) JIT
/// compilation and `String.intern` churn unloads classes and keeps RSS bounded across many cycles.
fn run_classloader_jit_unloading_no_leak(java_version: &str) -> Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/jit_gc_stress");
    let output = TempDir::new()?;
    let output_path = output.path().to_path_buf();
    let home = common::java::home(java_version)?;
    common::java::compile(
        &home,
        &source,
        &output_path,
        None,
        false,
        Duration::from_secs(30),
    )?;

    let hidden_bytes = std::fs::read(output_path.join("Test$HiddenTemplate.class"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(64 * 1024 * 1024)
                .allocation_threshold(512 * 1024)
                .threads(2)
                .build(),
        );
        let configuration = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(java_version)
            .class_path(ClassPath::from(std::slice::from_ref(&output_path)))
            .batch_compilation(false)
            .build()?;
        let vm = VM::new(configuration).await?;

        let byte_array = Value::new_object(
            vm.garbage_collector(),
            Reference::ByteArray(hidden_bytes.into_iter().map(u8::cast_signed).collect()),
        );

        // Warm up allocator, JIT caches, and JDK helper classes.
        for round in 0..5 {
            let _ = vm
                .try_invoke(
                    "Test",
                    "runEphemeralHiddenAndClassLoaderRound([BI)Ljava/lang/ref/WeakReference;",
                    &[byte_array.clone(), Value::Int(round)],
                )
                .await?;
        }
        vm.garbage_collector().collect_full()?;
        vm.garbage_collector().collect_full()?;
        let baseline_rss = get_rss_bytes();

        let mut weak_refs = Vec::new();
        for round in 5..35 {
            let weak_ref = vm
                .try_invoke(
                    "Test",
                    "runEphemeralHiddenAndClassLoaderRound([BI)Ljava/lang/ref/WeakReference;",
                    &[byte_array.clone(), Value::Int(round)],
                )
                .await?;
            weak_refs.push(weak_ref);
        }

        for _ in 0..4 {
            vm.garbage_collector().collect_full()?;
        }

        let mut cleared = 0usize;
        for weak_ref in &weak_refs {
            if let Value::Object(Some(_)) = weak_ref {
                let referent = weak_ref.as_object_ref()?.value("referent")?;
                if matches!(referent, Value::Object(None)) {
                    cleared += 1;
                }
            }
        }
        assert!(
            cleared > 0,
            "expected ephemeral classes to be unloaded after full GC cycles on Java {java_version} (0/{} cleared)",
            weak_refs.len()
        );

        let final_rss = get_rss_bytes();
        let growth = final_rss.saturating_sub(baseline_rss);
        assert!(
            growth < 192 * 1024 * 1024,
            "class/JIT unloading RSS growth of {} MiB on Java {java_version} exceeded 192 MiB budget",
            growth / (1024 * 1024)
        );

        drop(weak_refs);
        drop(byte_array);
        drop(vm);
        Ok(())
    })
}

#[test]
fn test_classloader_jit_unloading_no_leak_java8() -> Result<()> {
    run_classloader_jit_unloading_no_leak(JAVA_8_VERSION)
}

#[test]
fn test_classloader_jit_unloading_no_leak_java11() -> Result<()> {
    run_classloader_jit_unloading_no_leak(JAVA_11_VERSION)
}

#[test]
fn test_classloader_jit_unloading_no_leak_java17() -> Result<()> {
    run_classloader_jit_unloading_no_leak(JAVA_17_VERSION)
}

#[test]
fn test_classloader_jit_unloading_no_leak_java21() -> Result<()> {
    run_classloader_jit_unloading_no_leak(JAVA_21_VERSION)
}

#[test]
fn test_classloader_jit_unloading_no_leak_java25() -> Result<()> {
    run_classloader_jit_unloading_no_leak(JAVA_25_VERSION)
}

/// Verifies that creating, running GC, and dropping a VM does not crash (SIGBUS regression).
#[tokio::test]
async fn test_vm_gc_no_crash() -> Result<()> {
    let vm = VM::default().await?;
    vm.gc();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let obj = vm.object("java.lang.Integer", "I", &[42]).await?;
    vm.gc();
    tokio::time::sleep(Duration::from_millis(200)).await;

    drop(obj);
    drop(vm);
    Ok(())
}

/// Verifies that multiple VMs can be created and dropped sequentially without deadlock or crash.
#[tokio::test]
async fn test_vm_sequential_create_drop() -> Result<()> {
    for _ in 0..10 {
        let vm = VM::default().await?;
        vm.gc();
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(vm);
    }
    Ok(())
}

/// Verifies that dropping a JIT VM after executing bytecode with recursive calls and cached
/// `ldc` / `invokedynamic` constants breaks `FastFunction -> FastIcTable::owners` cycles so
/// both `VM` and its `GarbageCollector` (and 2 GiB Immix arena) are fully reclaimed.
#[tokio::test]
async fn test_jit_vm_drop_reclaims_collector() -> Result<()> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_jar_path = cargo_manifest
        .join("..")
        .join("classes")
        .join("classes.jar");
    let class_path = ClassPath::from(&[classes_jar_path]);
    let stdout_buffer = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));

    let configuration = ConfigurationBuilder::new()
        .class_path(class_path)
        .main_class("HelloWorld")
        .java_version(DEFAULT_JAVA_VERSION)
        .batch_compilation(false)
        .stdout(stdout_buffer)
        .build()?;
    let vm = VM::new(configuration).await?;
    let weak_vm = Arc::downgrade(&vm);
    let weak_gc = Arc::downgrade(vm.garbage_collector());

    let parameters = vec!["world!"];
    let result = vm.invoke_main(&parameters).await?;
    assert!(result.is_none());
    // Also exercise recursive JDK methods + `ldc` constants under eager JIT (`batch_compilation = false`).
    let s = vm
        .object("java.lang.StringBuilder", "Ljava/lang/String;", &["hello"])
        .await?;
    let _ = vm
        .invoke(
            "java.lang.StringBuilder",
            "toString()Ljava/lang/String;",
            &[s],
        )
        .await?;
    let _ = vm.wait_for_non_daemon_threads().await;

    drop(vm);
    assert_eq!(weak_vm.strong_count(), 0, "VM leaked after drop");
    assert_eq!(
        weak_gc.strong_count(),
        0,
        "GarbageCollector leaked after JIT VM drop (possible FastIcTable::owners cycle)"
    );
    Ok(())
}

/// Returns the current process resident set size in bytes (macOS/Linux/Windows).
fn get_rss_bytes() -> usize {
    #[cfg(target_os = "macos")]
    {
        // Use sysctl-style ps to get RSS for the current process
        std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map_or(0, |kb| kb * 1024) // ps reports in KB
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<usize>().ok())
            .map_or(0, |pages| pages * 4096)
    }
    #[cfg(target_os = "windows")]
    {
        use std::mem::{size_of, zeroed};

        #[repr(C)]
        #[expect(non_snake_case)]
        struct PROCESS_MEMORY_COUNTERS {
            cb: u32,
            PageFaultCount: u32,
            PeakWorkingSetSize: usize,
            WorkingSetSize: usize,
            QuotaPeakPagedPoolUsage: usize,
            QuotaPagedPoolUsage: usize,
            QuotaPeakNonPagedPoolUsage: usize,
            QuotaNonPagedPoolUsage: usize,
            PagefileUsage: usize,
            PeakPagefileUsage: usize,
        }

        #[expect(unsafe_code)]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut std::ffi::c_void;

            fn K32GetProcessMemoryInfo(
                process: *mut std::ffi::c_void,
                pmc: *mut PROCESS_MEMORY_COUNTERS,
                cb: u32,
            ) -> i32;
        }

        #[expect(unsafe_code)]
        // SAFETY: `PROCESS_MEMORY_COUNTERS` is a plain C struct valid when zeroed,
        // `GetCurrentProcess` returns a pseudo-handle for the current process, and `pmc` is a
        // valid writable pointer of size `pmc.cb`.
        unsafe {
            let mut pmc: PROCESS_MEMORY_COUNTERS = zeroed();
            pmc.cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap_or(0);
            if K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut pmc, pmc.cb) != 0 {
                pmc.WorkingSetSize
            } else {
                0
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        0
    }
}
