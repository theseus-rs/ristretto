//! WASI preview1 guest harness executing `ristretto_vm` with the live Cranelift-to-WebAssembly JIT
//! backend inside a `wasmtime` embedder.
//!
//! Built for `wasm32-wasip1` with exported growable `__indirect_function_table`:
//! ```text
//! RUSTFLAGS="-C link-arg=-zstack-size=8388608 -C link-arg=--export-table -C link-arg=--growable-table" \
//!   cargo build --release --target wasm32-wasip1 -p ristretto_vm \
//!     --no-default-features --features gui --example wasm_jit_guest
//! ```

#![cfg_attr(
    all(target_os = "wasi", target_env = "p1"),
    expect(
        unsafe_code,
        reason = "Wasmtime host compiler imports use C-ABI wasm_import_module FFI"
    )
)]
#![cfg_attr(
    all(target_os = "wasi", target_env = "p1"),
    expect(
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::cast_possible_truncation,
        clippy::too_many_lines,
        reason = "CLI guest harness prints test diagnostics and executes multi-assertion JIT suites"
    )
)]

#[cfg(not(all(target_os = "wasi", target_env = "p1")))]
fn main() {}

#[cfg(all(target_os = "wasi", target_env = "p1"))]
fn main() -> std::process::ExitCode {
    match run_guest() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[wasm-jit-guest] fatal error: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(all(target_os = "wasi", target_env = "p1"))]
mod guest {
    use ristretto_classloader::Value;
    use ristretto_gc::{Configuration as GcConfig, GarbageCollector};
    use ristretto_types::VM as _;
    use ristretto_vm::{
        ClassPath, ConfigurationBuilder, Error, Result, VM, VerifyMode, WasmJitHost,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[link(wasm_import_module = "ristretto_jit")]
    unsafe extern "C" {
        fn compile(
            wasm_ptr: *const u8,
            wasm_len: usize,
            err_ptr: *mut u8,
            err_cap: usize,
            err_len_out: *mut usize,
        ) -> u32;
        fn release(slot: u32);
    }

    #[derive(Debug, Default)]
    struct WasmtimeGuestJitHost {
        compiled: AtomicU64,
        released: AtomicU64,
    }

    impl WasmJitHost for WasmtimeGuestJitHost {
        fn compile_module(&self, wasm_bytes: &[u8]) -> std::result::Result<u32, String> {
            let mut err_buf = [0u8; 4096];
            let mut err_len: usize = 0;
            // SAFETY: Pointers are valid for the duration of the synchronous host import call.
            let slot = unsafe {
                compile(
                    wasm_bytes.as_ptr(),
                    wasm_bytes.len(),
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                    &raw mut err_len,
                )
            };
            if slot == u32::MAX {
                let len = err_len.min(err_buf.len());
                let slice = err_buf.get(..len).unwrap_or(&err_buf);
                let msg = String::from_utf8_lossy(slice).into_owned();
                return Err(if msg.is_empty() {
                    "host wasm JIT compilation failed".to_owned()
                } else {
                    msg
                });
            }
            self.compiled.fetch_add(1, Ordering::Relaxed);
            Ok(slot)
        }

        fn release_slot(&self, slot: u32) {
            self.released.fetch_add(1, Ordering::Relaxed);
            // SAFETY: `slot` was allocated by `compile`.
            unsafe {
                release(slot);
            }
        }
    }

    #[expect(
        clippy::struct_excessive_bools,
        reason = "CLI flag struct mirroring JVM launcher flags"
    )]
    struct GuestArgs {
        java_home: PathBuf,
        class_paths: Vec<PathBuf>,
        jar: Option<PathBuf>,
        suite: Option<String>,
        main_class: Option<String>,
        main_args: Vec<String>,
        xbatch: bool,
        interpreted: bool,
        headless: bool,
        verify_none: bool,
        heap_mib: usize,
    }

    fn parse_args() -> std::result::Result<GuestArgs, String> {
        let mut parsed = GuestArgs {
            java_home: PathBuf::from("/jdk"),
            class_paths: Vec::new(),
            jar: None,
            suite: None,
            main_class: None,
            main_args: Vec::new(),
            xbatch: false,
            interpreted: false,
            headless: false,
            verify_none: false,
            heap_mib: 128,
        };
        let mut iter = std::env::args().skip(1);
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--java-home" => {
                    parsed.java_home =
                        PathBuf::from(iter.next().ok_or("missing value for --java-home")?);
                }
                "--cp" => {
                    parsed
                        .class_paths
                        .push(PathBuf::from(iter.next().ok_or("missing value for --cp")?));
                }
                "--jar" => {
                    parsed.jar = Some(PathBuf::from(iter.next().ok_or("missing value for --jar")?));
                }
                "--suite" => {
                    parsed.suite = Some(iter.next().ok_or("missing value for --suite")?);
                }
                "--main" => {
                    parsed.main_class = Some(iter.next().ok_or("missing value for --main")?);
                }
                "--xbatch" => parsed.xbatch = true,
                "--interpreted" => parsed.interpreted = true,
                "--headless" => parsed.headless = true,
                "--verify-none" => parsed.verify_none = true,
                "--heap-mib" => {
                    let raw = iter.next().ok_or("missing value for --heap-mib")?;
                    parsed.heap_mib = raw
                        .parse::<usize>()
                        .map_err(|err| format!("invalid --heap-mib {raw}: {err}"))?;
                }
                "--" => {
                    parsed.main_args.extend(iter);
                    break;
                }
                other => {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
        Ok(parsed)
    }

    fn build_vm_config(
        args: &GuestArgs,
        host: &Arc<WasmtimeGuestJitHost>,
        xbatch_override: Option<bool>,
        heap_mib_override: Option<usize>,
        alloc_threshold_override: Option<usize>,
    ) -> Result<ristretto_vm::Configuration> {
        let heap_mib = heap_mib_override.unwrap_or(args.heap_mib);
        let mut gc_builder = GcConfig::builder()
            .max_heap_bytes(heap_mib.saturating_mul(1024 * 1024))
            .threads(0);
        if let Some(thresh) = alloc_threshold_override {
            gc_builder = gc_builder.allocation_threshold(thresh);
        }
        let gc = GarbageCollector::with_config(gc_builder.build());

        let mut builder = ConfigurationBuilder::new()
            .java_home(args.java_home.clone())
            .garbage_collector(gc)
            .interpreted(args.interpreted)
            .batch_compilation(!xbatch_override.unwrap_or(args.xbatch));
        if !args.interpreted {
            builder = builder.wasm_jit_host(Arc::clone(host) as Arc<dyn WasmJitHost>);
        }
        if !args.class_paths.is_empty() {
            builder = builder.class_path(ClassPath::from(&args.class_paths));
        }
        if let Some(jar) = &args.jar {
            builder = builder.jar(jar.clone());
        }
        if args.headless {
            builder = builder.add_system_property("java.awt.headless", "true");
        }
        if args.verify_none {
            builder = builder.verify_mode(VerifyMode::None);
        }
        builder.build()
    }

    fn report_metrics(label: &str, vm: &VM, host: &WasmtimeGuestJitHost) {
        let m = vm.metrics();
        eprintln!(
            "[wasm-jit-metrics] suite={label} compiled={} bailouts={} code_bytes={} compile_ms={} host_compiled={} host_released={}",
            m.total_compiles.load(Ordering::Relaxed),
            m.total_bailouts.load(Ordering::Relaxed),
            m.compiled_code_bytes.load(Ordering::Relaxed),
            m.total_compile_time_ms(),
            host.compiled.load(Ordering::Relaxed),
            host.released.load(Ordering::Relaxed),
        );
        #[cfg(feature = "execution-profile")]
        {
            let mut methods = vm.execution_profile().methods;
            methods.sort_by_key(|m| {
                std::cmp::Reverse(
                    m.compiled_entries
                        .saturating_add(m.interpreter_entries)
                        .saturating_add(m.intrinsic_entries)
                        .saturating_add(m.compiled_backedges),
                )
            });
            eprintln!("[wasm-jit-profile] top 30 methods:");
            for entry in methods.iter().take(30) {
                eprintln!(
                    "  comp={} interp={} intr={} be={} bytes={} state={} rej={:?} {}.{}{}",
                    entry.compiled_entries,
                    entry.interpreter_entries,
                    entry.intrinsic_entries,
                    entry.compiled_backedges,
                    entry.generated_code_bytes,
                    entry.compilation_state,
                    entry.rejection_reason,
                    entry.class,
                    entry.name,
                    entry.descriptor
                );
            }
        }
    }

    async fn run_fast_jit_suite(
        args: &GuestArgs,
        host: &Arc<WasmtimeGuestJitHost>,
    ) -> std::result::Result<(), String> {
        // Phase 1: TLAB + shadow frames + inlined exceptions + array stores + float/double rem +
        // stack traces + StackWalker + polymorphic calls.
        {
            let config = build_vm_config(args, host, Some(false), Some(24), Some(512 * 1024))
                .map_err(|e| format!("config error: {e:?}"))?;
            let vm = VM::new(config)
                .await
                .map_err(|e| format!("VM::new failed: {e:?}"))?;
            if !vm.is_jit_enabled() {
                return Err("expected Wasm JIT to be enabled".to_owned());
            }

            let stress_sum = vm
                .try_invoke("Test", "runTlabAndShadowFrameStress()J", &[] as &[Value])
                .await
                .map_err(|e| format!("runTlabAndShadowFrameStress failed: {e:?}"))?
                .as_i64()
                .map_err(|e| format!("as_i64: {e:?}"))?;
            let mut expected_sum = 0i64;
            for iter in 0..4000i64 {
                let mark = iter & 63;
                expected_sum += 16 * mark + 120;
            }
            if stress_sum != expected_sum {
                return Err(format!(
                    "runTlabAndShadowFrameStress mismatch: got {stress_sum}, expected {expected_sum}"
                ));
            }

            let caught = vm
                .try_invoke("Test", "runInlinedExceptionPropagation()I", &[] as &[Value])
                .await
                .map_err(|e| format!("runInlinedExceptionPropagation failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if caught != 64 * 111 {
                return Err(format!(
                    "runInlinedExceptionPropagation mismatch: got {caught}, expected {}",
                    64 * 111
                ));
            }

            let store_caught = vm
                .try_invoke("Test", "runArrayStoreChecks()I", &[] as &[Value])
                .await
                .map_err(|e| format!("runArrayStoreChecks failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if store_caught != 32 {
                return Err(format!(
                    "runArrayStoreChecks mismatch: got {store_caught}, expected 32"
                ));
            }

            let rem_ok = vm
                .try_invoke("Test", "runFloatDoubleRemainder()I", &[] as &[Value])
                .await
                .map_err(|e| format!("runFloatDoubleRemainder failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if rem_ok != 64 {
                return Err(format!(
                    "runFloatDoubleRemainder mismatch: got {rem_ok}, expected 64"
                ));
            }

            let trace = vm
                .try_invoke(
                    "Test",
                    "runDirectAndInlinedStackTrace()Ljava/lang/String;",
                    &[] as &[Value],
                )
                .await
                .map_err(|e| format!("runDirectAndInlinedStackTrace failed: {e:?}"))?
                .as_string()
                .map_err(|e| format!("as_string: {e:?}"))?;
            let expected_trace = "inlinedLeaf,directMid,directMid,directMid,throwChain,runDirectAndInlinedStackTrace";
            if trace != expected_trace {
                return Err(format!(
                    "runDirectAndInlinedStackTrace mismatch: got {trace:?}, expected {expected_trace:?}"
                ));
            }

            let walked = vm
                .try_invoke(
                    "Test",
                    "runStackWalkerFromDirectAndInlinedJit()Ljava/lang/String;",
                    &[] as &[Value],
                )
                .await
                .map_err(|e| format!("runStackWalkerFromDirectAndInlinedJit failed: {e:?}"))?
                .as_string()
                .map_err(|e| format!("as_string: {e:?}"))?;
            let expected_walked = "inlinedWalkerLeaf,walkMid,walkMid,walkMid,walkChain,runStackWalkerFromDirectAndInlinedJit";
            if walked != expected_walked {
                return Err(format!(
                    "runStackWalkerFromDirectAndInlinedJit mismatch: got {walked:?}, expected {expected_walked:?}"
                ));
            }

            let poly_sum = vm
                .try_invoke(
                    "Test",
                    "runPolymorphicVirtualAndInterface()I",
                    &[] as &[Value],
                )
                .await
                .map_err(|e| format!("runPolymorphicVirtualAndInterface failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if poly_sum != 2176 {
                return Err(format!(
                    "runPolymorphicVirtualAndInterface mismatch: got {poly_sum}, expected 2176"
                ));
            }

            let indy_out = vm
                .try_invoke(
                    "Test",
                    "runInvokedynamicLambdasAndConcat()Ljava/lang/String;",
                    &[] as &[Value],
                )
                .await
                .map_err(|e| format!("runInvokedynamicLambdasAndConcat failed: {e:?}"))?
                .as_string()
                .map_err(|e| format!("as_string: {e:?}"))?;
            if indy_out != "total=4126,fmt=indy:12,ok=true" {
                return Err(format!(
                    "runInvokedynamicLambdasAndConcat mismatch: got {indy_out:?}"
                ));
            }

            let sync_sum = vm
                .try_invoke(
                    "Test",
                    "runSynchronizedMethodsAndBlocks()I",
                    &[] as &[Value],
                )
                .await
                .map_err(|e| format!("runSynchronizedMethodsAndBlocks failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if sync_sum != 360 {
                return Err(format!(
                    "runSynchronizedMethodsAndBlocks mismatch: got {sync_sum}, expected 360"
                ));
            }

            let wait_notify_sum = vm
                .try_invoke("Test", "runSynchronizedWaitNotify()I", &[] as &[Value])
                .await
                .map_err(|e| format!("runSynchronizedWaitNotify failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if wait_notify_sum != 210 {
                return Err(format!(
                    "runSynchronizedWaitNotify mismatch: got {wait_notify_sum}, expected 210"
                ));
            }

            let contention_sum = vm
                .try_invoke(
                    "Test",
                    "runSynchronizedContentionStress()I",
                    &[] as &[Value],
                )
                .await
                .map_err(|e| format!("runSynchronizedContentionStress failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if contention_sum != 6000 {
                return Err(format!(
                    "runSynchronizedContentionStress mismatch: got {contention_sum}, expected 6000"
                ));
            }

            report_metrics("fast_jit_phase1", &vm, host);
        }

        // Phase 2: -Xbatch synchronous first-call compile + host Error::Exit through finally.
        {
            let config = build_vm_config(args, host, Some(true), Some(24), None)
                .map_err(|e| format!("config error: {e:?}"))?;
            let vm = VM::new(config)
                .await
                .map_err(|e| format!("VM::new failed: {e:?}"))?;
            if !vm.is_jit_enabled() {
                return Err("expected Wasm JIT to be enabled under -Xbatch".to_owned());
            }

            let val = vm
                .try_invoke("Test", "simpleNoLoop(I)I", &[Value::Int(20)])
                .await
                .map_err(|e| format!("simpleNoLoop failed: {e:?}"))?
                .as_i32()
                .map_err(|e| format!("as_i32: {e:?}"))?;
            if val != 43 {
                return Err(format!("simpleNoLoop mismatch: got {val}, expected 43"));
            }

            let exit_res = vm
                .try_invoke("Test", "runHostErrorThroughFinally()I", &[] as &[Value])
                .await;
            if !matches!(exit_res, Err(Error::Exit(42))) {
                return Err(format!(
                    "expected Error::Exit(42) to unwind past finally, got {exit_res:?}"
                ));
            }
            report_metrics("fast_jit_xbatch", &vm, host);
        }

        if host.compiled.load(Ordering::Relaxed) == 0 {
            return Err("expected host wasm JIT to compile at least one module".to_owned());
        }
        println!("PASS fast_jit");
        Ok(())
    }

    async fn run_tier2_jit_suite(
        args: &GuestArgs,
        host: &Arc<WasmtimeGuestJitHost>,
    ) -> std::result::Result<(), String> {
        let config = build_vm_config(args, host, Some(true), Some(32), Some(512 * 1024))
            .map_err(|e| format!("config error: {e:?}"))?;
        let vm = VM::new(config)
            .await
            .map_err(|e| format!("VM::new failed: {e:?}"))?;
        if !vm.is_jit_enabled() {
            return Err("expected Wasm JIT to be enabled".to_owned());
        }

        // 1. CHA Virtual devirtualization + dynamic subclass invalidation.
        let mut expected_base = 0i64;
        let mut expected_sub = 0i64;
        for i in 0..200i64 {
            expected_base += i * 2 + 1;
            expected_sub += i * 3 + 7;
        }
        let virtual_phase1 = vm
            .try_invoke("Test", "testChaVirtualPhase1()J", &[] as &[Value])
            .await
            .map_err(|e| format!("testChaVirtualPhase1: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if virtual_phase1 != expected_base {
            return Err(format!(
                "testChaVirtualPhase1 mismatch: got {virtual_phase1}, expected {expected_base}"
            ));
        }

        let virtual_phase2 = vm
            .try_invoke("Test", "testChaVirtualPhase2()J", &[] as &[Value])
            .await
            .map_err(|e| format!("testChaVirtualPhase2: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if virtual_phase2 != expected_base + expected_sub {
            return Err(format!(
                "testChaVirtualPhase2 mismatch: got {virtual_phase2}, expected {}",
                expected_base + expected_sub
            ));
        }

        // 2. CHA Interface devirtualization + dynamic 2nd implementor invalidation.
        let mut expected_first_impl = 0i64;
        let mut expected_second_impl = 0i64;
        for i in 0..200i64 {
            expected_first_impl += i + 5;
            expected_second_impl += i * 4 - 1;
        }
        let iface_phase1 = vm
            .try_invoke("Test", "testChaInterfacePhase1()J", &[] as &[Value])
            .await
            .map_err(|e| format!("testChaInterfacePhase1: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if iface_phase1 != expected_first_impl {
            return Err(format!(
                "testChaInterfacePhase1 mismatch: got {iface_phase1}, expected {expected_first_impl}"
            ));
        }

        let iface_phase2 = vm
            .try_invoke("Test", "testChaInterfacePhase2()J", &[] as &[Value])
            .await
            .map_err(|e| format!("testChaInterfacePhase2: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if iface_phase2 != expected_first_impl + expected_second_impl {
            return Err(format!(
                "testChaInterfacePhase2 mismatch: got {iface_phase2}, expected {}",
                expected_first_impl + expected_second_impl
            ));
        }

        // 3. Tier-2 bimorphic speculative inlining + 3rd concrete class guard-miss fallback.
        let mut expected_two = 0i64;
        for r in 0..20i64 {
            expected_two += r + 3;
            expected_two += (r + 1) * 2 - 1;
            expected_two += (r + 2) + 3;
            expected_two += (r + 3) * 2 - 1;
        }
        let mut expected_three = 0i64;
        for r in 0..20i64 {
            expected_three += r + 3;
            expected_three += (r + 1) * 2 - 1;
            expected_three += (r + 2) + 11;
        }
        let poly = vm
            .try_invoke("Test", "testBimorphicAndGuardMiss()J", &[] as &[Value])
            .await
            .map_err(|e| format!("testBimorphicAndGuardMiss: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if poly != expected_two * 40 + expected_three {
            return Err(format!(
                "testBimorphicAndGuardMiss mismatch: got {poly}, expected {}",
                expected_two * 40 + expected_three
            ));
        }

        // 4. Escape Analysis Lock Elision + escaping lock contention.
        let mut expected_elided = 0i32;
        for i in 1..=10_000i32 {
            expected_elided = expected_elided.wrapping_add(i & 7);
        }
        let elided = vm
            .try_invoke("Test", "runLockElision(I)I", &[Value::Int(10_000)])
            .await
            .map_err(|e| format!("runLockElision: {e:?}"))?
            .as_i32()
            .map_err(|e| format!("as_i32: {e:?}"))?;
        if elided != expected_elided {
            return Err(format!(
                "runLockElision mismatch: got {elided}, expected {expected_elided}"
            ));
        }

        let contended = vm
            .try_invoke("Test", "runEscapingLockContention()I", &[] as &[Value])
            .await
            .map_err(|e| format!("runEscapingLockContention: {e:?}"))?
            .as_i32()
            .map_err(|e| format!("as_i32: {e:?}"))?;
        if contended != 10_000 {
            return Err(format!(
                "runEscapingLockContention mismatch: got {contended}, expected 10000"
            ));
        }

        // 5. Escape Analysis Scalar Replacement across GC cycles & returned helper objects.
        let mut expected_scalar = 0i64;
        for i in 0..250i32 {
            let narrow = i64::from(i.wrapping_add(100) as i8);
            let len = if i % 50 == 0 { 3i64 } else { 2i64 };
            expected_scalar += i64::from(i * 3) + narrow + len;
        }
        let sr = vm
            .try_invoke("Test", "runScalarReplacementWithGc(I)J", &[Value::Int(250)])
            .await
            .map_err(|e| format!("runScalarReplacementWithGc: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if sr != expected_scalar {
            return Err(format!(
                "runScalarReplacementWithGc mismatch: got {sr}, expected {expected_scalar}"
            ));
        }

        let mut expected_vec = 0.0f64;
        for i in 0..500 {
            let x = f64::mul_add(f64::from(i), 0.5, 1.5);
            let y = f64::mul_add(f64::from(i), 0.25, 2.5);
            expected_vec += x + y;
        }
        let vec_bits = vm
            .try_invoke(
                "Test",
                "runScalarReturnedFromHelper(I)J",
                &[Value::Int(500)],
            )
            .await
            .map_err(|e| format!("runScalarReturnedFromHelper: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if vec_bits != expected_vec.to_bits().cast_signed() {
            return Err(format!(
                "runScalarReturnedFromHelper mismatch: got {vec_bits}, expected {}",
                expected_vec.to_bits().cast_signed()
            ));
        }

        // 6. Hot-Loop OSR inside <clinit>.
        let mut expected_clinit = 0i64;
        for i in 0..20_000i64 {
            expected_clinit += i * 3 - 1;
        }
        let osr = vm
            .try_invoke("Test", "runClinitOsr()J", &[] as &[Value])
            .await
            .map_err(|e| format!("runClinitOsr: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if osr != expected_clinit {
            return Err(format!(
                "runClinitOsr mismatch: got {osr}, expected {expected_clinit}"
            ));
        }

        // 7. Mid-loop one-way CHA deoptimization trap.
        let mut expected_deopt = 0i64;
        for i in 0..10i64 {
            let f = |k: i64| if i < 5 { k + 10 } else { k * 5 + 1 };
            expected_deopt += f(i) + f(i + 1);
        }
        for j in 0..4i64 {
            expected_deopt += j * 5 + 1;
        }
        let deopt = vm
            .try_invoke("Test", "runMidLoopChaDeopt()J", &[] as &[Value])
            .await
            .map_err(|e| format!("runMidLoopChaDeopt: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if deopt != expected_deopt {
            return Err(format!(
                "runMidLoopChaDeopt mismatch: got {deopt}, expected {expected_deopt}"
            ));
        }

        // 8. Tail Self-Recursion Elimination (TCE) + infinite tail StackOverflowError.
        let tail_sum = vm
            .try_invoke("Test", "runDeepTailRecursion(I)J", &[Value::Int(2_000)])
            .await
            .map_err(|e| format!("runDeepTailRecursion: {e:?}"))?
            .as_i64()
            .map_err(|e| format!("as_i64: {e:?}"))?;
        if tail_sum != 2_000 * 2_001 / 2 {
            return Err(format!(
                "runDeepTailRecursion mismatch: got {tail_sum}, expected {}",
                2_000 * 2_001 / 2
            ));
        }

        let caught_overflow = vm
            .try_invoke("Test", "runInfiniteTailOverflow()Z", &[] as &[Value])
            .await
            .map_err(|e| format!("runInfiniteTailOverflow: {e:?}"))?
            .as_bool()
            .map_err(|e| format!("as_bool: {e:?}"))?;
        if !caught_overflow {
            return Err("infinite tail recursion must throw StackOverflowError".to_owned());
        }

        report_metrics("tier2_jit", &vm, host);
        if host.compiled.load(Ordering::Relaxed) == 0 {
            return Err("expected host wasm JIT to compile at least one module".to_owned());
        }
        println!("PASS tier2_jit");
        Ok(())
    }

    async fn run_main_entry(
        args: &GuestArgs,
        host: &Arc<WasmtimeGuestJitHost>,
    ) -> std::result::Result<(), String> {
        let config = build_vm_config(args, host, None, None, None)
            .map_err(|e| format!("config error: {e:?}"))?;
        let vm = VM::new(config)
            .await
            .map_err(|e| format!("VM::new failed: {e:?}"))?;
        if !args.interpreted && !vm.is_jit_enabled() {
            return Err("expected Wasm JIT to be enabled".to_owned());
        }
        let arg_refs: Vec<&str> = args.main_args.iter().map(String::as_str).collect();
        let res = if let Some(main_class) = &args.main_class {
            vm.invoke_class_main(main_class, &arg_refs).await
        } else {
            vm.invoke_main(&arg_refs).await
        };
        let label = args.main_class.as_deref().unwrap_or("jar_main");
        report_metrics(label, &vm, host);
        match res {
            Ok(_) | Err(Error::Exit(0)) => Ok(()),
            Err(Error::Exit(code)) => Err(format!("Java main exited with non-zero code {code}")),
            Err(err) => Err(format!("Java main failed: {err:?}")),
        }
    }

    pub(super) fn run_guest() -> std::result::Result<(), String> {
        let args = parse_args()?;
        let host = Arc::new(WasmtimeGuestJitHost::default());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("tokio runtime failed: {err}"))?;
        runtime.block_on(async {
            match args.suite.as_deref() {
                Some("fast_jit") => run_fast_jit_suite(&args, &host).await,
                Some("tier2_jit") => run_tier2_jit_suite(&args, &host).await,
                Some(other) => Err(format!("unknown --suite {other}")),
                None => run_main_entry(&args, &host).await,
            }
        })
    }
}

#[cfg(all(target_os = "wasi", target_env = "p1"))]
use guest::run_guest;
