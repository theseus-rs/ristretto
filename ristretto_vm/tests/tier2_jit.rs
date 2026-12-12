//! End-to-end integration tests for Stage-4 Tier-2 JIT optimizations:
//! - Class Hierarchy Analysis (CHA) virtual & interface devirtualization + dynamic invalidation
//! - Tier-2 monomorphic/bimorphic profile-guided speculative inlining + guard-miss fallback
//! - Escape Analysis Lock Elision (non-escaping) & mutual exclusion preservation (escaping)
//! - Escape Analysis Scalar Replacement across GC cycles & returned helper allocations
//! - Hot-Loop On-Stack Replacement (OSR) from Stage-3 Register VM into Cranelift native code
#![cfg(all(
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    ),
    target_endian = "little",
    not(any(target_os = "dragonfly", target_os = "solaris"))
))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

mod common;

use ristretto_classloader::{JAVA_25_VERSION, Value};
use ristretto_gc::{Configuration, GarbageCollector};
use ristretto_vm::{ClassPath, ConfigurationBuilder, Result, VM};
use std::path::PathBuf;
use std::time::Duration;

fn compile_fixture(fixture_dir: &str, out_dir: &str) -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures").join(fixture_dir);
    let output = root.join("../target").join(out_dir);
    let home = common::java::home(JAVA_25_VERSION)?;
    common::java::compile(
        &home,
        &source,
        &output,
        None,
        false,
        Duration::from_secs(30),
    )?;
    Ok(output)
}

#[expect(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    reason = "single VM integration test covering all Stage-4 Tier-2 JIT features end-to-end"
)]
#[test]
fn tier2_cha_speculative_inlining_ea_and_osr_parity() -> Result<()> {
    let output = compile_fixture("tier2_jit", "tier2-jit-fixtures")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            Configuration::builder()
                .max_heap_bytes(32 * 1024 * 1024)
                .allocation_threshold(512 * 1024)
                .threads(2)
                .build(),
        );
        let config = ConfigurationBuilder::new()
            .garbage_collector(gc)
            .java_version(JAVA_25_VERSION)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .batch_compilation(false)
            .build()?;
        let vm = VM::new(config).await?;
        assert!(vm.is_jit_enabled(), "must run with native fast JIT enabled");

        // 1. CHA Virtual devirtualization + dynamic subclass load invalidation.
        let mut expected_base = 0i64;
        let mut expected_sub = 0i64;
        for i in 0..200i64 {
            expected_base += i * 2 + 1;
            expected_sub += i * 3 + 7;
        }
        let virtual_phase1 = vm
            .try_invoke("Test", "testChaVirtualPhase1()J", &[] as &[Value])
            .await?
            .as_i64()?;
        assert_eq!(virtual_phase1, expected_base);

        let virtual_phase2 = vm
            .try_invoke("Test", "testChaVirtualPhase2()J", &[] as &[Value])
            .await?
            .as_i64()?;
        assert_eq!(virtual_phase2, expected_base + expected_sub);

        // 2. CHA Interface devirtualization + dynamic 2nd implementor invalidation.
        let mut expected_first_impl = 0i64;
        let mut expected_second_impl = 0i64;
        for i in 0..200i64 {
            expected_first_impl += i + 5;
            expected_second_impl += i * 4 - 1;
        }
        let iface_phase1 = vm
            .try_invoke("Test", "testChaInterfacePhase1()J", &[] as &[Value])
            .await?
            .as_i64()?;
        assert_eq!(iface_phase1, expected_first_impl);

        let iface_phase2 = vm
            .try_invoke("Test", "testChaInterfacePhase2()J", &[] as &[Value])
            .await?
            .as_i64()?;
        assert_eq!(iface_phase2, expected_first_impl + expected_second_impl);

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
            .await?
            .as_i64()?;
        assert_eq!(poly, expected_two * 40 + expected_three);

        // 4. Escape Analysis Lock Elision (local) + escaping multi-threaded lock contention.
        let mut expected_elided = 0i32;
        for i in 1..=10_000i32 {
            expected_elided = expected_elided.wrapping_add(i & 7);
        }
        let elided = vm
            .try_invoke("Test", "runLockElision(I)I", &[Value::Int(10_000)])
            .await?
            .as_i32()?;
        assert_eq!(elided, expected_elided);

        let contended = vm
            .try_invoke("Test", "runEscapingLockContention()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(contended, 10_000);

        // 5. Escape Analysis Scalar Replacement with narrow sub-int fields, reference fields,
        //    mid-loop System.gc(), and returned helper objects.
        let mut expected_scalar = 0i64;
        for i in 0..250i32 {
            let narrow = i64::from(i.wrapping_add(100) as i8);
            let len = if i % 50 == 0 { 3i64 } else { 2i64 };
            expected_scalar += i64::from(i * 3) + narrow + len;
        }
        let sr = vm
            .try_invoke("Test", "runScalarReplacementWithGc(I)J", &[Value::Int(250)])
            .await?
            .as_i64()?;
        assert_eq!(sr, expected_scalar);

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
            .await?
            .as_i64()?;
        assert_eq!(vec_bits, expected_vec.to_bits().cast_signed());

        // 6. Hot-Loop OSR inside <clinit> (20,000 backedges > 4,096 OSR threshold).
        let mut expected_clinit = 0i64;
        for i in 0..20_000i64 {
            expected_clinit += i * 3 - 1;
        }
        let osr = vm
            .try_invoke("Test", "runClinitOsr()J", &[] as &[Value])
            .await?
            .as_i64()?;
        assert_eq!(osr, expected_clinit);

        // 7. Mid-loop one-way CHA deoptimization trap (with local slot reuse across loops).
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
            .await?
            .as_i64()?;
        assert_eq!(deopt, expected_deopt);

        // 8. Tail Self-Recursion Elimination (TCE): deep tail recursion succeeds without native
        //    stack growth, while infinite tail recursion still throws `StackOverflowError`.
        let tail_sum = vm
            .try_invoke("Test", "runDeepTailRecursion(I)J", &[Value::Int(2_000)])
            .await?
            .as_i64()?;
        assert_eq!(tail_sum, 2_000 * 2_001 / 2);

        let caught_overflow = vm
            .try_invoke("Test", "runInfiniteTailOverflow()Z", &[] as &[Value])
            .await?
            .as_bool()?;
        assert!(
            caught_overflow,
            "infinite tail recursion must still throw StackOverflowError"
        );

        Ok(())
    })
}
