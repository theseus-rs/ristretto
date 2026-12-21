//! WASI Preview 3 command component executing `ristretto_vm` with the live Cranelift-to-WebAssembly JIT
//! backend inside a `wasmtime` embedder.
//!
//! Built for `wasm32-wasip3` with exported growable `__indirect_function_table`:
//! ```text
//! RUSTFLAGS="-C link-arg=-zstack-size=8388608 -C link-arg=--export-table -C link-arg=--growable-table" \
//!   cargo build --release --target wasm32-wasip3 -p ristretto_vm \
//!     --no-default-features --features gui --example wasm_jit_guest
//! ```

#![cfg_attr(
    target_os = "wasi",
    expect(
        clippy::print_stdout,
        clippy::print_stderr,
        clippy::too_many_lines,
        reason = "CLI guest harness prints test diagnostics and executes multi-assertion JIT suites"
    )
)]

#[cfg(not(target_os = "wasi"))]
fn main() {}

#[cfg(target_os = "wasi")]
fn main() -> std::process::ExitCode {
    match run_guest() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[wasm-jit-guest] fatal error: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "wasi")]
#[expect(
    clippy::same_length_and_capacity,
    reason = "wit-bindgen lifts canonical ABI strings with capacity equal to their length"
)]
mod guest {
    use ristretto_classloader::Value;
    use ristretto_gc::{Configuration as GcConfig, GarbageCollector};
    use ristretto_types::{DisplayBackend, DisplayEvent, Modifiers, VM as _};
    use ristretto_vm::{
        ClassPath, ConfigurationBuilder, Error, Result, VM, VerifyMode, VirtualDisplayBackend,
        WasmJitHost,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    wit_bindgen::generate!({ path: "wit", world: "jit-guest", generate_all });

    #[derive(Debug, Default)]
    struct WasmtimeGuestJitHost {
        compiled: AtomicU64,
        released: AtomicU64,
    }

    impl WasmJitHost for WasmtimeGuestJitHost {
        fn compile_module(&self, wasm_bytes: &[u8]) -> std::result::Result<u32, String> {
            let slot = ristretto::jit::compiler::compile(wasm_bytes)?;
            self.compiled.fetch_add(1, Ordering::Relaxed);
            Ok(slot)
        }

        fn release_slot(&self, slot: u32) {
            self.released.fetch_add(1, Ordering::Relaxed);
            ristretto::jit::compiler::release(slot);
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
        for i in 0..250u8 {
            let narrow = i64::from(i.wrapping_add(100).cast_signed());
            let len = if i % 50 == 0 { 3i64 } else { 2i64 };
            expected_scalar += i64::from(i) * 3 + narrow + len;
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
            Err(Error::Throwable(t)) => {
                let _ = vm
                    .invoke(
                        "java.lang.Throwable",
                        "printStackTrace()V",
                        std::slice::from_ref(&t),
                    )
                    .await;
                Err(format!("Java main failed: Throwable({t:?})"))
            }
            Err(err) => Err(format!("Java main failed: {err:?}")),
        }
    }

    fn hash_vga_region(width: u32, height: u32, pixels: &[u32]) -> u32 {
        let w = width as usize;
        let h = height as usize;
        let start = 48.min(h).saturating_mul(w);
        let Some(vga) = pixels.get(start..) else {
            return 0;
        };
        if vga.is_empty() {
            return 0;
        }
        let step = (vga.len() / 512).max(1);
        let mut hash = 2_166_136_261u32;
        for &px in vga.iter().step_by(step) {
            hash = (hash ^ (px & 0x00FF_FFFF)).wrapping_mul(16_777_619);
        }
        hash
    }

    fn count_doom_vga_metrics(width: u32, height: u32, pixels: &[u32]) -> (usize, usize, usize) {
        let stride = width as usize;
        let rows = height as usize;
        let mut toolbar_dark = 0usize;
        for row_y in 0..36.min(rows) {
            if let Some(row) = pixels.get(row_y * stride..(row_y + 1) * stride) {
                toolbar_dark += row
                    .iter()
                    .filter(|&&px| (px & 0x00FF_FFFF) == 0x001E_293B)
                    .count();
            }
        }
        let mut doom_pixels = 0usize;
        let mut colors = std::collections::HashSet::new();
        for row_y in 48.min(rows)..rows {
            let Some(row) = pixels.get(row_y * stride..(row_y + 1) * stride) else {
                continue;
            };
            for &px in row {
                let rgb = px & 0x00FF_FFFF;
                if rgb == 0 || rgb == 0x00EE_EEEE {
                    continue;
                }
                let r = (rgb >> 16) & 0xFF;
                let g = (rgb >> 8) & 0xFF;
                let b = rgb & 0xFF;
                if r > 30 || g > 30 || b > 30 {
                    doom_pixels += 1;
                }
                if colors.len() < 32 {
                    colors.insert(rgb);
                }
            }
        }
        (toolbar_dark, doom_pixels, colors.len())
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "FPS and MHz telemetry computes floating-point averages"
    )]
    async fn run_jpc_gui_fps_suite(
        args: &GuestArgs,
        host: &Arc<WasmtimeGuestJitHost>,
    ) -> std::result::Result<(), String> {
        use std::sync::Mutex;
        use std::sync::atomic::AtomicBool;
        use std::time::{Duration, Instant};

        let backend = Arc::new(VirtualDisplayBackend::new(1024, 768));
        let recording = Arc::new(AtomicBool::new(false));
        let frame_events: Arc<Mutex<Vec<(Instant, u32)>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let backend_cb = Arc::clone(&backend);
            let recording_cb = Arc::clone(&recording);
            let events_cb = Arc::clone(&frame_events);
            backend.set_flush_callback(Arc::new(move |win| {
                if !recording_cb.load(Ordering::Relaxed) {
                    return;
                }
                let Some(wid) = win else {
                    return;
                };
                let mut hash = 0u32;
                let mut ok = false;
                backend_cb.with_surface(wid, &mut |pixels, w, h| {
                    if w >= 300 && h >= 200 {
                        hash = hash_vga_region(w, h, pixels);
                        ok = true;
                    }
                });
                if ok && let Ok(mut guard) = events_cb.lock() {
                    guard.push((Instant::now(), hash));
                }
            }));
        }

        let gc = GarbageCollector::with_config(
            GcConfig::builder()
                .max_heap_bytes(args.heap_mib.saturating_mul(1024 * 1024))
                .threads(0)
                .build(),
        );
        let mut builder = ConfigurationBuilder::new()
            .java_home(args.java_home.clone())
            .garbage_collector(gc)
            .interpreted(args.interpreted)
            .batch_compilation(!args.xbatch)
            .add_system_property("os.name", "Linux")
            .display_backend(Arc::clone(&backend) as Arc<dyn DisplayBackend>);
        if !args.interpreted {
            builder = builder.wasm_jit_host(Arc::clone(host) as Arc<dyn WasmJitHost>);
        }
        if let Some(jar) = &args.jar {
            builder = builder.jar(jar.clone());
        }
        let config = builder
            .build()
            .map_err(|e| format!("config error: {e:?}"))?;
        let vm = VM::new(config)
            .await
            .map_err(|e| format!("VM::new failed: {e:?}"))?;

        let arg_refs: Vec<&str> = args.main_args.iter().map(String::as_str).collect();
        vm.invoke_main(&arg_refs)
            .await
            .map_err(|e| format!("invoke_main failed: {e:?}"))?;

        let vm_bg = Arc::clone(&vm);
        let measure_fut = async {
            let mut rendered_wid = None;
            for _ in 0..600 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                for wid in backend.window_list() {
                    if !backend.is_window_visible(wid) {
                        continue;
                    }
                    let Some((w, h, pixels)) = backend.snapshot_window(wid) else {
                        continue;
                    };
                    let (toolbar_dark, doom_pixels, colors) = count_doom_vga_metrics(w, h, &pixels);
                    if toolbar_dark > 2000 && doom_pixels > 50_000 && colors >= 16 {
                        rendered_wid = Some(wid);
                        break;
                    }
                }
                if rendered_wid.is_some() {
                    break;
                }
            }
            let Some(wid) = rendered_wid else {
                return Err("DOOM did not reach VGA graphics mode in WASI GUI".to_owned());
            };

            // Enter E1M1 gameplay (same 4x Enter sequence as native and browser benchmarks).
            tokio::time::sleep(Duration::from_millis(2000)).await;
            for step in 0..4i64 {
                backend.push_event(DisplayEvent::KeyPressed {
                    window: wid,
                    key_code: 0x0A,
                    key_location: 1,
                    key_char: Some('\n'),
                    raw_code: 0,
                    modifiers: Modifiers::empty(),
                    timestamp_ms: step * 10 + 1,
                });
                backend.push_event(DisplayEvent::KeyReleased {
                    window: wid,
                    key_code: 0x0A,
                    key_location: 1,
                    key_char: Some('\n'),
                    raw_code: 0,
                    modifiers: Modifiers::empty(),
                    timestamp_ms: step * 10 + 2,
                });
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            // Warm up steady state.
            tokio::time::sleep(Duration::from_secs(8)).await;

            backend.push_event(DisplayEvent::KeyPressed {
                window: wid,
                key_code: 0x27,
                key_location: 1,
                key_char: None,
                raw_code: 0,
                modifiers: Modifiers::empty(),
                timestamp_ms: 100,
            });
            tokio::time::sleep(Duration::from_millis(250)).await;
            recording.store(true, Ordering::Relaxed);
            let measure_start = Instant::now();
            let mut prev_idx = 0usize;
            let mut last_hash = 0u32;
            let mut has_last_hash = false;
            let mut total_flushes = 0usize;
            let mut total_distinct = 0usize;
            let mut min_sec_distinct = usize::MAX;
            let mut mhz_samples = Vec::new();
            let mut first_distinct_t: Option<Instant> = None;
            let mut last_distinct_t: Option<Instant> = None;
            let mut prev_distinct_t: Option<Instant> = None;
            let mut prev_host_compiled = host.compiled.load(Ordering::Relaxed);
            let mut prev_jit_compile_ms = vm.metrics().total_compile_time_ms();
            let _ = vm.garbage_collector().drain_completed_cycles();

            for sec in 1..=10u64 {
                let target = measure_start + Duration::from_secs(sec);
                let now = Instant::now();
                if target > now {
                    tokio::time::sleep(target - now).await;
                }
                let title = backend
                    .all_window_snapshots()
                    .into_iter()
                    .find(|w| w.id == wid)
                    .map_or_default(|w| w.title);
                if let Some(mhz_str) = title
                    .rsplit("— ")
                    .next()
                    .and_then(|s| s.strip_suffix(" MHz"))
                    && let Ok(mhz) = mhz_str.trim().parse::<f64>()
                {
                    mhz_samples.push(mhz);
                }
                let slice: Vec<(Instant, u32)> = {
                    let guard = frame_events
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let out = guard.get(prev_idx..).unwrap_or_default().to_vec();
                    prev_idx = guard.len();
                    out
                };
                let mut distinct = 0usize;
                let mut dts_ms = Vec::new();
                for &(t, h) in &slice {
                    if !has_last_hash || h != last_hash {
                        distinct += 1;
                        last_hash = h;
                        has_last_hash = true;
                        if first_distinct_t.is_none() {
                            first_distinct_t = Some(t);
                        }
                        last_distinct_t = Some(t);
                        if let Some(prev_t) = prev_distinct_t {
                            let dt = t.saturating_duration_since(prev_t).as_secs_f64() * 1000.0;
                            dts_ms.push(dt);
                        }
                        prev_distinct_t = Some(t);
                    }
                }
                dts_ms.sort_by(f64::total_cmp);
                let med_dt = dts_ms.get(dts_ms.len() / 2).copied().unwrap_or(0.0);
                let max_dt = dts_ms.last().copied().unwrap_or(0.0);
                let over40 = dts_ms.iter().filter(|&&d| d > 40.0).count();
                total_flushes += slice.len();
                total_distinct += distinct;
                min_sec_distinct = min_sec_distinct.min(distinct);
                let cur_host_compiled = host.compiled.load(Ordering::Relaxed);
                let delta_compiled = cur_host_compiled.saturating_sub(prev_host_compiled);
                prev_host_compiled = cur_host_compiled;
                let cur_jit_compile_ms = vm.metrics().total_compile_time_ms();
                let delta_jit_ms = cur_jit_compile_ms.saturating_sub(prev_jit_compile_ms);
                prev_jit_compile_ms = cur_jit_compile_ms;
                let cycles = vm.garbage_collector().drain_completed_cycles();
                eprintln!(
                    "[wasi_gui_doom] sec {sec}: title=\"{title}\" flushes={}/s distinct={distinct}/s dt(med={med_dt:.1}ms max={max_dt:.1}ms >40ms={over40}) comp=+{delta_compiled} jit_ms=+{delta_jit_ms} gc=+{}",
                    slice.len(),
                    cycles.len(),
                );
            }
            let elapsed_s = measure_start.elapsed().as_secs_f64();
            recording.store(false, Ordering::Relaxed);
            backend.push_event(DisplayEvent::KeyReleased {
                window: wid,
                key_code: 0x27,
                key_location: 1,
                key_char: None,
                raw_code: 0,
                modifiers: Modifiers::empty(),
                timestamp_ms: 200,
            });
            backend.push_event(DisplayEvent::WindowCloseRequested { window: wid });

            let span_s = match (first_distinct_t, last_distinct_t) {
                (Some(a), Some(b)) => b.saturating_duration_since(a).as_secs_f64(),
                _ => 0.0,
            };
            let true_fps = if span_s > 0.0 && total_distinct >= 2 {
                (total_distinct - 1) as f64 / span_s
            } else {
                0.0
            };
            let avg_fps = total_distinct as f64 / elapsed_s;
            let avg_mhz = if mhz_samples.is_empty() {
                0.0
            } else {
                mhz_samples.iter().sum::<f64>() / mhz_samples.len() as f64
            };
            Ok((
                elapsed_s,
                avg_mhz,
                total_flushes,
                total_distinct,
                avg_fps,
                true_fps,
                min_sec_distinct,
            ))
        };

        let result = tokio::select! {
            _ = vm_bg.drive_background_tasks() => {
                Err("VM background tasks exited unexpectedly".to_owned())
            }
            res = measure_fut => res,
        };
        vm.cancel_background_tasks();
        let (
            elapsed_s,
            avg_mhz,
            total_flushes,
            total_distinct,
            avg_fps,
            true_fps,
            min_sec_distinct,
        ) = result?;
        report_metrics("jpc_gui_fps", &vm, host);
        println!(
            "WASI_GUI_DOOM_SUMMARY: elapsed={elapsed_s:.3}s avgMhz={avg_mhz:.2} totalFlushes={total_flushes} totalDistinct={total_distinct} avgDistinct={avg_fps:.2} trueFps={true_fps:.2} minSec={min_sec_distinct}",
        );
        Ok(())
    }

    pub(super) fn run_guest() -> std::result::Result<(), String> {
        let args = parse_args()?;
        let host = Arc::new(WasmtimeGuestJitHost::default());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .event_interval(1)
            .build()
            .map_err(|err| format!("tokio runtime failed: {err}"))?;
        runtime.block_on(async {
            match args.suite.as_deref() {
                Some("fast_jit") => run_fast_jit_suite(&args, &host).await,
                Some("tier2_jit") => run_tier2_jit_suite(&args, &host).await,
                Some("jpc_gui_fps") => run_jpc_gui_fps_suite(&args, &host).await,
                Some(other) => Err(format!("unknown --suite {other}")),
                None => run_main_entry(&args, &host).await,
            }
        })
    }
}

#[cfg(target_os = "wasi")]
use guest::run_guest;
