//! Executes reference processing and finalization in Ristretto on supported JDK class libraries.
#![cfg(not(target_family = "wasm"))]
#![expect(clippy::panic_in_result_fn)]
mod common;
use ristretto_classloader::{
    JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Value,
};
use ristretto_types::VM as _;
use ristretto_vm::{
    ClassPath, ConfigurationBuilder, Error, JavaError, JavaObject, Result, Thread, VM,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn compile_reference_fixture(output_name: &str) -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/gc");
    let output = root.join("../target").join(output_name);
    let home = common::java::home(JAVA_25_VERSION)?;
    common::java::compile(
        &home,
        &source,
        &output,
        Some("8"),
        false,
        Duration::from_secs(30),
    )?;
    Ok(output)
}

#[test]
fn hidden_strong_referent_survives_reference_native_calls() -> Result<()> {
    let output = compile_reference_fixture("gc-hidden-reference-fixtures")?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            for version in [JAVA_8_VERSION, JAVA_25_VERSION] {
                let config = ConfigurationBuilder::new()
                    .java_version(version)
                    .class_path(ClassPath::from(std::slice::from_ref(&output)))
                    .build()?;
                let vm = VM::new(config).await?;
                let args: &[Value] = &[];
                vm.invoke("Test", "createHiddenReference()V", args).await?;
                assert!(
                    vm.try_invoke("Test", "readsBaseReferent()Z", args)
                        .await?
                        .as_bool()?
                );
                if version == JAVA_25_VERSION {
                    let class = vm.class("Test").await?;
                    let hidden = class.static_value("hidden")?;
                    let target = class.static_value("baseTarget")?;
                    let shadow = hidden.as_object_ref()?.value("referent")?;
                    for (candidate, expected) in [(target, true), (shadow, false)] {
                        let result = vm
                            .try_invoke(
                                "java/lang/ref/Reference",
                                "refersTo(Ljava/lang/Object;)Z",
                                &[hidden.clone(), candidate],
                            )
                            .await?;
                        assert_eq!(result.as_bool()?, expected);
                    }
                }
                vm.invoke("Test", "clearBaseReferent()V", args).await?;
                vm.invoke("Test", "createHiddenPendingPair()V", args)
                    .await?;
                vm.garbage_collector().collect_full()?;
                vm.garbage_collector().collect_full()?;
                assert!(
                    vm.try_invoke("Test", "hiddenStrongFieldSurvives()Z", args)
                        .await?
                        .as_bool()?
                );
                let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
                let mut seen = 0;
                while seen != 3 {
                    let next = vm
                        .try_invoke("Test", "pollHiddenPair()I", args)
                        .await?
                        .as_i32()?;
                    assert!(
                        [0, 1, 2].contains(&next) && seen & next == 0,
                        "unexpected queue entry on {version}: {next}"
                    );
                    seen |= next;
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "incomplete hidden pair on {version}: {seen}"
                    );
                    tokio::task::yield_now().await;
                }
                assert!(
                    vm.try_invoke("Test", "hiddenQueueFieldsSurvive()Z", args)
                        .await?
                        .as_bool()?
                );
            }
            Ok(())
        })
}

#[test]
fn reference_ordering_resurrection_and_finalization_once() -> Result<()> {
    let output = compile_reference_fixture("gc-reference-fixtures")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        for version in [
            JAVA_8_VERSION,
            JAVA_11_VERSION,
            JAVA_17_VERSION,
            JAVA_21_VERSION,
            JAVA_25_VERSION,
        ] {
            let gc = ristretto_gc::GarbageCollector::with_config(
                ristretto_gc::Configuration::builder().threads(4).build(),
            );
            let config = ConfigurationBuilder::new()
                .garbage_collector(gc)
                .java_version(version)
                .class_path(ClassPath::from(std::slice::from_ref(&output)))
                .build()?;
            let vm = VM::new(config).await?;
            assert_eq!(
                vm.invoke("Test", "cloneCopies()Z", &[] as &[Value]).await?,
                Some(Value::from(true))
            );
            vm.invoke("Test", "allocate()V", &[] as &[Value]).await?;
            let class = vm.class("Test").await?;
            vm.garbage_collector().collect_full()?;
            vm.garbage_collector().collect_full()?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while class.static_value("finalized")?.as_i32()? == 0 {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "finalizer did not run on {version}"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(class.static_value("finalized")?.as_i32()?, 1, "{version}");
            assert!(!class.static_value("resurrected")?.is_null(), "{version}");
            assert!(
                class
                    .static_value("weak")?
                    .as_object_ref()?
                    .value("referent")?
                    .is_null(),
                "{version}"
            );
            vm.invoke("Test", "release()V", &[] as &[Value]).await?;
            vm.garbage_collector().collect_full()?;
            vm.garbage_collector().collect_full()?;
            assert_eq!(class.static_value("finalized")?.as_i32()?, 1, "{version}");
            let mut queued = 0;
            while queued != 3 {
                if let Some(value) = vm.invoke("Test", "poll()I", &[] as &[Value]).await? {
                    queued |= value.as_i32()?;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "references not enqueued on {version}: {queued}"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            vm.invoke("Test", "allocateFinalizableReference()V", &[] as &[Value])
                .await?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while class.static_value("referenceOwnerFinalized")?.as_i32()? == 0 {
                vm.garbage_collector().collect_full()?;
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "Reference subclass finalizer did not run on {version}"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            assert_eq!(
                class.static_value("referenceOwnerCleared")?.as_i32()?,
                1,
                "weak clearing must include finalizable Reference objects on {version}"
            );
        }
        check_allocation_pressure(output.clone()).await?;
        Ok(())
    })
}

async fn check_allocation_pressure(output: PathBuf) -> Result<()> {
    let gc = ristretto_gc::GarbageCollector::with_config(
        ristretto_gc::Configuration::builder()
            .diagnostics(true)
            .threads(4)
            .max_heap_bytes(16 * 1024 * 1024)
            .allocation_threshold(1024 * 1024)
            .build(),
    );
    let config = ConfigurationBuilder::new()
        .java_version(JAVA_25_VERSION)
        .class_path(ClassPath::from(std::slice::from_ref(&output)))
        .garbage_collector(gc.clone())
        .build()?;
    let vm = VM::new(config).await?;
    assert_eq!(
        vm.invoke("Test", "catchOom()Z", &[] as &[Value]).await?,
        Some(Value::from(true))
    );
    gc.collect_full()?;
    assert!(gc.managed_bytes() < 16 * 1024 * 1024);
    let before_clone = gc.diagnostics();
    assert_eq!(
        vm.invoke("Test", "cloneOom()Z", &[] as &[Value]).await?,
        Some(Value::from(true))
    );
    let after_clone = gc.diagnostics();
    assert_eq!(
        after_clone.allocation_recovery.count, before_clone.allocation_recovery.count,
        "Object.clone ran a full recovery cycle on its requesting task"
    );
    assert!(
        after_clone.async_allocation_recovery.count > before_clone.async_allocation_recovery.count
    );
    check_string_pressure(&vm).await?;
    check_runtime_object_pressure(&vm).await?;
    // Single oversized allocation exceeding max_heap_bytes (32 MiB > 16 MiB) must still clear
    // all softly-reachable SoftReferences before throwing OutOfMemoryError.
    assert_eq!(
        vm.invoke(
            "Test",
            "oversizedOomClearsSoftReference(I)Z",
            &[Value::Int(32 * 1024 * 1024)],
        )
        .await?,
        Some(Value::from(true)),
        "single oversized allocation exceeding -Xmx must clear SoftReferences before OOM"
    );
    Ok(())
}

async fn check_string_pressure(vm: &Arc<VM>) -> Result<()> {
    let thread = Thread::new(&Arc::downgrade(vm), 1_000_000);
    thread.class("java.lang.String").await?;
    let gc = vm.garbage_collector();
    gc.collect_full()?;
    let source = Value::try_new_object(
        gc,
        ristretto_classloader::Reference::from(vec![7i8; 9 * 1024 * 1024]),
    )?;
    let input = "a".repeat(9 * 1024 * 1024);
    let before = gc.diagnostics();
    assert!(matches!(
        input.to_object(&thread).await,
        Err(Error::JavaError(JavaError::OutOfMemoryError(_)))
    ));
    let after = gc.diagnostics();
    assert_eq!(
        after.allocation_recovery.count, before.allocation_recovery.count,
        "String conversion ran full recovery cycles on its requesting task"
    );
    assert!(after.async_allocation_recovery.count > before.async_allocation_recovery.count);
    assert!(source.as_byte_vec_ref()?.iter().all(|&byte| byte == 7));
    Ok(())
}

async fn check_runtime_object_pressure(vm: &Arc<VM>) -> Result<()> {
    use ristretto_gc::{Gc, Trace};
    struct LiveBytes(Vec<u8>);
    // SAFETY: this fixture contains no outgoing GC references.
    #[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
    unsafe impl Trace for LiveBytes {
        fn trace(&self, _: &ristretto_gc::GarbageCollector) {}
        fn external_size(&self) -> usize {
            self.0.len()
        }
    }

    let thread = Thread::new(&Arc::downgrade(vm), 1_000_001);
    thread.class("java.lang.Object").await?;
    let gc = vm.garbage_collector();
    gc.collect_full()?;
    gc.collect_full()?;
    let limit = 16 * 1024 * 1024;
    let overhead = Gc::allocation_size(&LiveBytes(Vec::new()))?;
    let length = limit - gc.managed_bytes() - overhead;
    // A pinned host payload isolates logical exhaustion from arena fragmentation.
    let live = Gc::try_new_async(gc, LiveBytes(vec![7u8; length])).await?;
    let before = gc.diagnostics();
    assert!(
        matches!(
            thread.object("java.lang.Object", "", &[] as &[Value]).await,
            Err(Error::JavaError(JavaError::OutOfMemoryError(_)))
        ),
        "runtime constructor bypassed the managed heap limit"
    );
    let after = gc.diagnostics();
    assert_eq!(
        after.allocation_recovery.count,
        before.allocation_recovery.count
    );
    assert!(after.async_allocation_recovery.count > before.async_allocation_recovery.count);
    assert!(gc.managed_bytes() <= limit);
    assert!(live.0.iter().all(|&byte| byte == 7));
    Ok(())
}

fn compile_named_fixture(
    fixture_subdir: &str,
    file_name: &str,
    output_name: &str,
    java_release: Option<&str>,
) -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures").join(fixture_subdir);
    let output = root.join("../target").join(output_name);
    let home = common::java::home(JAVA_25_VERSION)?;
    let result = common::java::compile_sources(
        &home,
        &source,
        &output,
        &[source.join(file_name)],
        &[],
        java_release,
        false,
        Duration::from_secs(30),
    )?;
    assert!(
        result.success(),
        "javac failed for {fixture_subdir}/{file_name}: {}",
        result.stderr
    );
    Ok(output)
}

fn java_byte_array(vm: &Arc<VM>, bytes: &[u8]) -> Result<Value> {
    let signed: Vec<i8> = bytes.iter().map(|&b| b.cast_signed()).collect();
    Ok(Value::try_new_object(
        vm.garbage_collector(),
        ristretto_classloader::Reference::from(signed),
    )?)
}

#[test]
fn custom_classloader_unloading_string_intern_and_type_table_recycling() -> Result<()> {
    let harness_dir = compile_named_fixture(
        "gc_unloading",
        "UnloadingTest.java",
        "gc-unloading-harness",
        Some("8"),
    )?;
    let payload_dir = compile_named_fixture(
        "gc_unloading",
        "SelfCyclePayload.java",
        "gc-unloading-payload",
        Some("8"),
    )?;
    let payload_bytes = std::fs::read(payload_dir.join("SelfCyclePayload.class"))?;

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            for version in [JAVA_8_VERSION, JAVA_25_VERSION] {
                let config = ConfigurationBuilder::new()
                    .java_version(version)
                    .class_path(ClassPath::from(std::slice::from_ref(&harness_dir)))
                    .build()?;
                let vm = VM::new(config).await?;
                let gc = vm.garbage_collector();
                let bytes_arg = java_byte_array(&vm, &payload_bytes)?;
                let no_args: &[Value] = &[];

                // 1. Custom ClassLoader with static self-cycle (SelfCyclePayload.INSTANCE = new SelfCyclePayload()):
                //    must stay alive while an instance is reachable, then unload completely once released.
                vm.invoke(
                    "UnloadingTest",
                    "setupSelfCycle([B)V",
                    std::slice::from_ref(&bytes_arg),
                )
                .await?;
                gc.collect_full_async().await?;
                gc.collect_full_async().await?;
                assert!(
                    vm.try_invoke("UnloadingTest", "allSelfCycleRefsAlive()Z", no_args)
                        .await?
                        .as_bool()?,
                    "live instance must keep ClassLoader, Class mirror, and static fields alive on {version}"
                );

                vm.invoke("UnloadingTest", "releaseSelfCycleInstance()V", no_args)
                    .await?;
                gc.collect_full_async().await?;
                gc.collect_full_async().await?;
                assert!(
                    vm.try_invoke("UnloadingTest", "allSelfCycleRefsCleared()Z", no_args)
                        .await?
                        .as_bool()?,
                    "unreachable ClassLoader + static self-cycle must unload cleanly on {version}"
                );

                // 2. String.intern() weak pool reclamation & == identity preservation.
                assert!(
                    vm.try_invoke("UnloadingTest", "setupInternTest()Z", no_args)
                        .await?
                        .as_bool()?,
                    "intern() must preserve == identity on {version}"
                );
                gc.collect_full_async().await?;
                gc.collect_full_async().await?;
                assert!(
                    vm.try_invoke("UnloadingTest", "verifyInternAfterGc()Z", no_args)
                        .await?
                        .as_bool()?,
                    "unreachable interned string must be reclaimed while live interned string keeps == identity on {version}"
                );

                // 3. Repeated load/unload must recycle TypeTable IDs rather than leaking monotonically.
                if version == JAVA_25_VERSION {
                    check_type_table_recycling(&vm, &bytes_arg).await?;
                }
            }
            Ok(())
        })
}

async fn check_type_table_recycling(vm: &Arc<VM>, bytes_arg: &Value) -> Result<()> {
    let gc = vm.garbage_collector();
    // Warm up reflection / loader paths once before sampling TypeTable high-water mark.
    assert!(
        vm.try_invoke(
            "UnloadingTest",
            "loadAndDropEphemeral([B)Z",
            std::slice::from_ref(bytes_arg),
        )
        .await?
        .as_bool()?
    );
    gc.collect_full_async().await?;
    gc.collect_full_async().await?;

    let baseline_high_water = gc.types().high_water_type_id();
    let baseline_unloaded = vm
        .metrics()
        .unloaded_classes
        .load(std::sync::atomic::Ordering::Relaxed);

    let rounds = 30u64;
    for _ in 0..rounds {
        assert!(
            vm.try_invoke(
                "UnloadingTest",
                "loadAndDropEphemeral([B)Z",
                std::slice::from_ref(bytes_arg),
            )
            .await?
            .as_bool()?
        );
        gc.collect_full_async().await?;
        gc.collect_full_async().await?;
    }

    let after_high_water = gc.types().high_water_type_id();
    let after_unloaded = vm
        .metrics()
        .unloaded_classes
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        after_unloaded >= baseline_unloaded + rounds,
        "expected at least {rounds} unloaded classes, got {baseline_unloaded} -> {after_unloaded}"
    );
    assert!(
        after_high_water <= baseline_high_water + 8,
        "TypeTable high-water mark leaked across {rounds} unload rounds: {baseline_high_water} -> {after_high_water}"
    );
    Ok(())
}

#[test]
fn weak_hidden_class_unloads_while_defining_loader_stays_live() -> Result<()> {
    let harness_dir = compile_named_fixture(
        "gc_hidden",
        "HiddenTest.java",
        "gc-hidden-harness",
        Some("17"),
    )?;
    let payload_dir = compile_named_fixture(
        "gc_hidden",
        "HiddenPayload.java",
        "gc-hidden-payload",
        Some("17"),
    )?;
    let payload_bytes = std::fs::read(payload_dir.join("HiddenPayload.class"))?;

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async {
            for version in [JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION] {
                let config = ConfigurationBuilder::new()
                    .java_version(version)
                    .class_path(ClassPath::from(std::slice::from_ref(&harness_dir)))
                    .build()?;
                let vm = VM::new(config).await?;
                let gc = vm.garbage_collector();
                let bytes_arg = java_byte_array(&vm, &payload_bytes)?;
                let no_args: &[Value] = &[];

                assert!(
                    vm.try_invoke(
                        "HiddenTest",
                        "setupHiddenClasses([B)Z",
                        std::slice::from_ref(&bytes_arg),
                    )
                    .await?
                    .as_bool()?,
                    "failed to define hidden classes on {version}"
                );
                gc.collect_full_async().await?;
                gc.collect_full_async().await?;
                assert!(
                    vm.try_invoke("HiddenTest", "weakHiddenAlive()Z", no_args)
                        .await?
                        .as_bool()?,
                    "live instance must keep weak hidden class and static fields alive on {version}"
                );

                vm.invoke("HiddenTest", "releaseWeakHiddenInstance()V", no_args)
                    .await?;
                gc.collect_full_async().await?;
                gc.collect_full_async().await?;
                assert!(
                    vm.try_invoke("HiddenTest", "weakHiddenUnloadedAndStrongAlive()Z", no_args)
                        .await?
                        .as_bool()?,
                    "weak hidden class must unload while defining loader and STRONG hidden class remain live on {version}"
                );
            }
            Ok(())
        })
}
