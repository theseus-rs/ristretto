# Pure-Rust Cranelift Optimization Roadmap: Reaching ≥ 50% of OpenJDK 25 C2

**Target**: Steady-state geometric mean **≥ 50.0% of OpenJDK 25 default (HotSpot C2 + G1)** across all **19 standard benchmarks** (AWFY 14 + NIST SciMark 2.0 5), with **every individual benchmark ≥ 35.0%**.

**Architectural Constraints**:
- **Pure-Rust Cranelift-only** (no LLVM or C++ dependencies; preserve fast Rust builds and MIT/Apache-2.0 cleanliness).
- Preserve **zero-STW Generational Immix GC** invariants (bounded per-mutator stalls, exact `FastShadowFrame` / stack-map rooting, flat card + SATB barriers).
- Preserve **100% JVMS/JLS conformance** (all 1,609 differential conformance cases across Java 8–25) and **`wasm32-wasip3` compatibility**.

---

## 1. Executive Diagnosis: Why Baseline Geomean Is 2.3% When Hot Loops Already Hit 75–81%

Our verified baseline ([`PERFORMANCE.md`](PERFORMANCE.md), `171/171` native runs passed, `0` failures) reveals a striking bimodal split:

| Regime | Benchmarks | Ristretto JIT vs. OpenJDK 25 C2 | OpenJDK 25 C1 (Ref) |
|---|---|---:|---:|
| **Already exceeding 50% target** | `Mandelbrot` (81.4%), `SciMark_SOR` (75.0%) | **75.0%–81.4%** | 81.5%–90.1% |
| **Already above 35% floor** | `Sieve` (44.0%), `Permute` (38.0%), `Queens` (37.3%), `SciMark_SparseMatMult` (36.2%) | **36.2%–44.0%** | 42.6%–110.2% |
| **Moderate overhead (5–22× slower)** | `List` (17.8%), `Richards` (12.7%), `SciMark_FFT` (9.2%), `Bounce` (4.5%) | **4.5%–17.8%** | 11.0%–75.2% |
| **FFI / slow-path cliffs (230–1,580× slower)** | `SciMark_LU` (0.43%), `SciMark_MonteCarlo` (0.32%), `Storage` (0.27%), `Json` (0.20%), `DeltaBlue` (0.19%), `CD` (0.18%), `Towers` (0.07%), `Havlak` (0.07%), `NBody` (0.06%) | **0.06%–0.43%** | 6.1%–60.2% |
| **Overall Geomean (19 benchmarks)** | All 19 | **2.33%** | **50.83%** |

### Key Strategic Takeaways

1. **OpenJDK 25 C1 (`-XX:TieredStopAtLevel=1`) already achieves 50.83% geomean of C2** (`62.7%` AWFY Micro, `43.5%` AWFY Macro, `40.7%` SciMark 2.0), even without C2's sea-of-nodes loop vectorizer. Its only severe outlier below 35% is `SciMark_MonteCarlo` (`6.1%`) because C1 lacks escape-analysis lock elision.
2. **Ristretto's Cranelift backend already generates competitive machine code** (`75%–81%` of C2 on `Mandelbrot` and `SciMark_SOR`, `36%–44%` on `Sieve`, `Permute`, `Queens`, `SciMark_SparseMatMult`) whenever hot loops stay out of async FFI fallbacks.
3. **Every single one of the 9 cliff benchmarks (`0.06%–0.43%`) is caused by a small, concrete set of 6 missing fast paths** — verified directly by our `--features execution-profile` telemetry (`results/execution_profile.json`) and code audit of `ristretto_jit/src/fast/` and `ristretto_vm/src/fast_jit/`.
4. Eliminating those 6 cliffs alone jumps the overall geomean **~12×** (from `2.3%` to `~28–34%`), and pairing that with Tier-1 overhead reductions + profile-guided Tier-2 Cranelift inlining & escape analysis puts Ristretto cleanly at **~58%–68% geomean** with **all 19 benchmarks ≥ 35%**.

---

## 2. Measured Bottleneck Matrix (Telemetry-Verified Root Causes)

Every entry below is backed by recorded counts from `--features execution-profile` (`2` warmup + `2` measured iterations):

| Benchmark | Baseline vs. C2 | Primary Measured Bottlenecks (from `execution_profile.json` & code audit) |
|---|---:|---|
| `NBody` | **0.06%** (1,581×) | **30.0M** async intrinsic calls (`Double.doubleToRawLongBits` 10.0M + `Double.longBitsToDouble` 5.0M per iter inside JDK 25 `FdLibm.Sqrt` because `Math.sqrt` is not a Cranelift intrinsic). |
| `Havlak` | **0.07%** (1,435×) | **9.59M** capturing-lambda `invokedynamic` slow calls (`ConstantCallSite.getTarget` + `$$Lambda.<init>` stuck in `INDY_SLOW_ONLY`) + **6.49M** non-final `Object.<init>()` async calls + typed-array `aastore` slow path + `System.arraycopy` (6.9k/iter). |
| `Towers` | **0.07%** (1,351×) | `emit_aastore` only fast-paths `Object[]`; every `TowersDisk[]` store (`piles[pile] = disk`, 1.64M/iter) traps to async `jit_fast_aastore_slow`. |
| `CD` | **0.18%** (554×) | Combines `Double.doubleToRawLongBits`/`longBitsToDouble` (316k/iter), non-final `Object.<init>()` (204k/iter), capturing-lambda `INDY_SLOW_ONLY` (48k/iter), typed-array `aastore`, `System.arraycopy`, `Object.hashCode`, and virtual dispatch. |
| `DeltaBlue` | **0.19%** (528×) | **232k** capturing-lambda `INDY_SLOW_ONLY` calls + non-final `Object.<init>()` (122k/iter) + typed-array `aastore` + megamorphic `AbstractConstraint` (>4 subclasses overflowing 4-slot `CallIc` PIC into async `jit_fast_invoke_slow`). |
| `Json` | **0.20%** (490×) | **570k** `System.arraycopy` async intrinsic calls + **76k** non-final `Object.<init>()` async calls + String/array helper call overhead. |
| `Storage` | **0.27%** (368×) | **1.09M** capturing-lambda `INDY_SLOW_ONLY` calls (`Storage$$Lambda.<init>`). |
| `SciMark_MonteCarlo` | **0.32%** (311×) | **2.0M** `public final synchronized double Random.nextDouble()` calls/iter: `ACC_SYNCHRONIZED` blocks inlining and forces FFI `jit_fast_monitorenter`/`monitorexit` (`guard_ffi` + GC root handle + Rust monitor table) on every sample. |
| `SciMark_LU` | **0.43%** (233×) | **2.02M** async intrinsic calls (`Double.doubleToRawLongBits` + `longBitsToDouble` inside JDK 25 `Math.abs(double)` during pivot search) + per-element bounds checks. |
| `Bounce` | **4.5%** (22.1×) | Typed-array `aastore` (`Ball[]`) + capturing-lambda `INDY_SLOW_ONLY` (`6k` calls) + non-final `Object.<init>()`. |
| `SciMark_FFT` | **9.2%** (10.8×) | **193k** async intrinsic calls (`Double.doubleToRawLongBits` via `FdLibm.Sin`/`Cos`) + per-element array bounds checks + `atomic_load` loop safepoint barrier. |
| `Richards` | **12.7%** (7.9×) | Polymorphic `TaskControlBlock`/`TaskState` dispatch (5 atomic loads per `CallIc`, shallow `MAX_INLINE_DEPTH = 2`, no CHA/profile-guided speculative inlining) + `FastShadowFrame` prologue overhead + capturing lambdas. |
| `List` | **17.8%** (5.6×) | Heavy per-call prologue/epilogue (`FastShadowFrame` 8 stores + chain link/unlink + `call_depth` + 5 `ctx_ptr` loads + `shadow.spill`) in tight recursive `tak`/`isShorterThan`. |
| `SciMark_SparseMatMult` | **36.2%** (2.8×) | Per-iteration null-check + `arr.length` load + bounds check on `val[i]`, `col[i]`, `x[col[i]]` (cleared at block boundaries) + `atomic_load` backedge safepoint barrier. |
| `Queens` | **37.3%** (2.7×) | Recursive prologue/epilogue (`FastShadowFrame`) + per-access `boolean[]` bounds checks + `bastore` runtime type check (`is_bool` branch on every store). |
| `Permute` | **38.0%** (2.6×) | Recursive prologue/epilogue (`FastShadowFrame` + `call_depth`) + `swap` array bounds checks. |
| `Sieve` | **44.0%** (2.3×) | Per-iteration `boolean[]` null/length/bounds checks + `bastore` `type_id == boolean[]` check + `atomic_load` backedge safepoint poll. |
| `SciMark_SOR` | **75.0%** (1.3×) | 6 `double[]` accesses/iter × (null check + length load + bounds check) + `atomic_load` backedge barrier preventing LICM/unrolling. |
| `Mandelbrot` | **81.4%** (1.2×) | `atomic_load` backedge safepoint poll inside inner escape loop (blocking Cranelift loop optimizations). |

---

## 3. Prioritized Engineering Roadmap (Pure-Rust Cranelift Only)

### Phase 1 — Eliminate the FFI / Async Slow-Path Cliffs (**COMPLETED**)
**Status**: **Implemented & Verified (`342/342` native+WASI + `19/19` profile runs passed, `0` failures)** | **Measured Overall Geomean**: **`2.33% → 20.64%`** (**8.86×** jump; min floor **`0.06% → 5.58%`**, **93.0×**) | **Deopt Required**: None

> **Phase 1 Measured Outcome (100% Generic JIT Architecture)**: All six planned items (P1.1–P1.6) — with **P1.5 implemented generically** via a unified Cranelift Sync-Intrinsic Trampoline Bridge accelerating all 2,479 `IntrinsicMethod::Sync` + `FastSync` VM intrinsics with zero method-specific hardcoding in `ristretto_jit`, plus lock-free per-thread `GlobalRoots` slot caching, lazy JIT TLAB flushing, generic `final`/`private` virtual `DIRECT_FAST` devirtualization, `LdcIc`, 6-entry positive `TypeCheckIc`, and synchronous `CallIc::MEGAMORPHIC` dispatch — eliminated every sub-1% cliff (`NBody` **304.6×**, `DeltaBlue` **120.6×**, `Havlak` **102.6×**, `Storage` **78.4×**, `Towers` **75.3×**, `CD` **65.3×**, `Json` **56.9×**, `SciMark_LU` **47.5×**, `SciMark_MonteCarlo` **17.6×**, `SciMark_FFT` **6.6×** → **59.3%** of C2; WASI also improved **`3.26% → 3.32%`** vs OpenJDK `-Xint`).
>
> | Category | Baseline vs. C2 | Phase 1 Actual vs. C2 | Speedup | OpenJDK 25 C1 (Ref) |
> |---|---:|---:|---:|---:|
> | AWFY Micro (9) | 4.26% | **24.77%** | **5.8×** | 61.34% |
> | AWFY Macro (5) | 0.36% | **11.20%** | **31.1×** | 42.79% |
> | SciMark 2.0 (5) | 5.10% | **27.38%** | **5.4×** | 39.24% |
> | **Overall Geomean (19)** | **2.33%** | **20.64%** | **8.86×** | **49.61%** |
> | Minimum Floor | 0.06% | **5.58%** (`Towers`) | **93.0×** | 6.25% (`SciMark_MonteCarlo`) |

All items are localized, non-speculative fast paths preserving zero-STW GC, JVMS/JLS conformance, and `wasm32-wasip3` compatibility:

#### P1.1 — Cranelift-Inline Math & Bit-Conversion Intrinsics
- **Files**: [`ristretto_jit/src/fast/compiler.rs`](../../ristretto_jit/src/fast/compiler.rs) (`KnownIntrinsic`, `classify_intrinsic`), [`ristretto_jit/src/fast/compiler/calls.rs`](../../ristretto_jit/src/fast/compiler/calls.rs) (`emit_invoke`), [`ristretto_vm/src/fast_jit.rs`](../../ristretto_vm/src/fast_jit.rs).
- **Changes**:
  - Lower directly to single Cranelift IR instructions:
    - `java/lang/Math.sqrt(D)D` & `StrictMath.sqrt(D)D` → `builder.ins().sqrt(v)` (IEEE-754 exact `sqrtsd` / `fsqrt`).
    - `java/lang/Math.abs(D)D` & `(F)F` → `builder.ins().fabs(v)`; `Math.abs(I)I` & `(J)J` → `builder.ins().iabs(v)`.
    - `Double.doubleToRawLongBits(D)J`, `Double.longBitsToDouble(J)D`, `Float.floatToRawIntBits(F)I`, `Float.intBitsToFloat(I)F` → `builder.ins().bitcast(...)`.
    - `Math.min/max(D/F)` (NaN-preserving select), `Math.fma(DDD)D` (when `isa.has_native_fma()`), `Integer/Long.bitCount` (`popcnt`), `numberOfTrailingZeros` (`ctz`), `reverseBytes` (`bswap`).
  - Add direct synchronous `extern "C"` leaf helper symbols (no `guard_ffi`, no `block_in_place`, no `FastStackSyncGuard`, no shadow spill needed!) for `Math.sin`, `Math.cos`, `Math.tan`, `Math.exp`, `Math.log`, `Math.pow` forwarding directly to `f64::{sin,cos,...}` (leaving `StrictMath` on `FdLibm` for exact cross-platform ulp conformance).
- **Expected Impact**: `NBody` `0.06% → ~60–80%`, `SciMark_LU` `0.43% → ~25–35%`, `SciMark_FFT` `9.2% → ~30–40%`, `CD` `~3×`.

#### P1.2 — Typed Reference Array `aastore` Fast Store-Check
- **Files**: [`ristretto_jit/src/fast/compiler/array_alloc.rs`](../../ristretto_jit/src/fast/compiler/array_alloc.rs) (`emit_aastore`, lines 288–310), [`ristretto_jit/src/fast/abi.rs`](../../ristretto_jit/src/fast/abi.rs), [`ristretto_vm/src/fast_jit/fields.rs`](../../ristretto_vm/src/fast_jit/fields.rs) (`jit_fast_aastore_slow`).
- **Changes**:
  - Currently `emit_aastore` only fast-paths `val == null || arr.type_id == Object[]`, forcing every typed array (`TowersDisk[]`, `Ball[]`, `BasicBlock[]`, `AbstractConstraint[]`) into async `jit_fast_aastore_slow`.
  - Add a **per-site `StoreCheckIc`** (2-entry inline cache of `(arr_tid, val_tid)` pairs) or check `arr_elem_tid == val_tid` via a compact read-only `array_elem_type_id[arr_tid]` table in `FastJitContext`:
    1. Fast-path 1: `val == null` → inline store.
    2. Fast-path 2: `arr.type_id == Object[]` OR `array_elem_type_id[arr.type_id] == val.type_id` (exact element type match — covers >95% of typed reference array stores in 2 loads + 1 compare!).
    3. Fast-path 3: `StoreCheckIc` hit `(arr.type_id, val.type_id)` (covers subclass-into-superclass-array stores like `EditConstraint` into `AbstractConstraint[]` in 1 compare!).
    4. Cold fallback: `jit_fast_aastore_slow` populates `StoreCheckIc` on legal store or throws `ArrayStoreException`.
  - Note: Array assignability between two already-loaded classes is immutable (even across class redefinition, since JVMS forbids changing superclass/interfaces on redefine), so no epoch seqlock is needed.
- **Expected Impact**: `Towers` `0.07% → ~25–40%` (**~450×**), `Bounce` `4.5% → ~18–25%`, large wins on `CD`, `DeltaBlue`, `Havlak`, `Richards`.

#### P1.3 — `IndyIc` Fast Path for Capturing Lambdas (`DirectMethodHandle$Constructor` / `REF_newInvokeSpecial`)
- **Files**: [`ristretto_vm/src/fast_jit/indy.rs`](../../ristretto_vm/src/fast_jit/indy.rs) (`try_resolve_direct_fast`, lines 321–368), [`ristretto_jit/src/fast/abi.rs`](../../ristretto_jit/src/fast/abi.rs) (`IndyIc`), [`ristretto_jit/src/fast/compiler/calls.rs`](../../ristretto_jit/src/fast/compiler/calls.rs) (`emit_invokedynamic`).
- **Changes**:
  - JDK 25 `LambdaMetafactory` represents capturing lambdas as a `ConstantCallSite` wrapping `DirectMethodHandle$Constructor` (`ReferenceKind::NewInvokeSpecial`) targeting `Enclosing$$Lambda.<init>(captured...)V`. Currently `indy.rs` rejects `DirectMethodHandle$Constructor` and marks the site `INDY_SLOW_ONLY`, causing `9.59M` async calls in `Havlak`, `1.09M` in `Storage`, and `232k` in `DeltaBlue`.
  - Extend `IndyIc` with a `CONSTRUCT_FAST` state caching `(type_id: u32, alloc_size: u32, ctor_fn_ptr: usize)` (retaining the lambda `Arc<Class>` and `Arc<FastFunction>` in `FastIcTable`).
  - In `emit_invokedynamic`: on `CONSTRUCT_FAST`, emit inline TLAB bump-allocation + zeroing (reusing `emit_new`'s exact TLAB path!) + direct `call_indirect` to `ctor_fn_ptr(ctx, new_obj, captured_args...)`, returning `new_obj`.
  - Eagerly compile `$$Lambda.<init>` (typically 6–15 bytecodes!) on first resolution so `CONSTRUCT_FAST` activates immediately on call #1 instead of waiting 16 invocations.
- **Expected Impact**: `Storage` `0.27% → ~30–45%` (**~130×**), `Havlak` **~20×**, `DeltaBlue` **~15×**, `CD` **~4×**, `Bounce` **~2×**.

#### P1.4 — Non-Final `Object.<init>()V` Finalizer-Free Elision
- **Files**: [`ristretto_vm/src/jit.rs`](../../ristretto_vm/src/jit.rs) (`InlineProvider::is_object_init_noop`), [`ristretto_vm/src/fast_jit/invoke.rs`](../../ristretto_vm/src/fast_jit/invoke.rs) (lines 79–85), [`ristretto_vm/src/vm.rs`](../../ristretto_vm/src/vm.rs).
- **Changes**:
  - Currently `Object.<init>()V` is only elided if the declaring class is `ACC_FINAL`. Every non-final class (`som.Vector`, `BasicBlock`, `SimpleLoop`, `Variable`, `JsonValue`, etc.) invokes async `Object.<init>()` (`6.49M` calls in `Havlak`, `204k` in `CD`, `122k` in `DeltaBlue`, `76k` in `Json`).
  - Track a VM-wide `AtomicBool` (`has_finalizable_class_loaded`) initialized to `false` (flipped to `true` only when a non-`Object` class overriding `finalize()V` is loaded — if it flips, trigger `Compiler::invalidate_all_for_redefinition`!). While `false` (or when `finalization_enabled == false`), `Object.<init>()V` is a compile-time no-op for **every** class!
  - Even when a finalizable class exists elsewhere in the VM, use per-class `has_finalizable_subclass` (invalidated on subclass load) or a 1-instruction `ObjectHeader` bit-test (`has_finalizer` bit in `mark_word` → skip slow call when 0!).
- **Expected Impact**: Eliminates `6.49M` async calls in `Havlak` (**~5–8×**), plus major speedups on `CD`, `DeltaBlue`, `Json`.

#### P1.5 — Generic Fast-JIT Sync-Intrinsic Bridge (`IntrinsicMethod::Sync` & `FastSync`)
- **Files**: [`ristretto_types/src/intrinsic.rs`](../../ristretto_types/src/intrinsic.rs), [`ristretto_types/src/parameters.rs`](../../ristretto_types/src/parameters.rs), [`ristretto_macros/src/intrinsic.rs`](../../ristretto_macros/src/intrinsic.rs), [`ristretto_intrinsics/build/registry.rs`](../../ristretto_intrinsics/build/registry.rs), [`ristretto_jit/src/fast/compiler/pipeline.rs`](../../ristretto_jit/src/fast/compiler/pipeline.rs), [`ristretto_jit/src/fast/compiler/calls.rs`](../../ristretto_jit/src/fast/compiler/calls.rs), [`ristretto_vm/src/fast_jit/intrinsics.rs`](../../ristretto_vm/src/fast_jit/intrinsics.rs), [`ristretto_vm/src/jit.rs`](../../ristretto_vm/src/jit.rs), [`ristretto_gc/src/handles.rs`](../../ristretto_gc/src/handles.rs), [`ristretto_gc/src/tlab.rs`](../../ristretto_gc/src/tlab.rs).
- **Changes**:
  - **Zero hardcoded VM intrinsics in `ristretto_jit`**: Instead of cherry-picking individual methods (`System.arraycopy`, `Object.getClass`, `Object.hashCode`, `System.identityHashCode`, `System.nanoTime`) in the JIT compiler, added `FastCompiler::compile_sync_intrinsic_trampoline` emitting lightweight fast-ABI trampolines calling a single generic `symbols::CALL_SYNC_INTRINSIC` (`jit_fast_call_sync_intrinsic`) bridge, cached per `Arc<Method>` in `Compiler::fast_cache` and wired uniformly into `CallIc` (`DIRECT_FAST`, `POLYMORPHIC_FAST`, `MEGAMORPHIC`) and `IndyIc`.
  - **Covers all 2,479 `IntrinsicMethod::Sync` methods** plus mostly-sync **`IntrinsicMethod::FastSync { try_sync, async_fallback }`** methods (via optional `fast_sync = fn` attribute on `#[intrinsic_method(...)]`, used by `Object.getClass()` to serve already-materialized `Class` mirrors lock-free across JIT, interpreter, and WASI).
  - **Generic runtime overhead eliminations** benefiting the entire VM:
    - Stack-backed `Parameters` inline capacity bumped from 4 → 6 (`SmallVec<[Value; 6]>`), eliminating heap allocation on calls up to 6 arguments (including 5-arg `System.arraycopy`).
    - Lock-free chunked `GlobalRoots` with per-thread `ThreadRootCache` and single-writer counters (eliminating `Mutex<GlobalShard>` locks and global atomic RMWs on steady-state `GcObject` rooting/unrooting across JIT, interpreter, and WASI).
    - Deferred `ExecutionContext::with_lazy_jit_tlab_flush` skipping `slot.tlab.lock()` on entry and exit for non-allocating sync intrinsics while flushing lazily on demand if an intrinsic allocates or triggers GC.
    - Generic `CallTarget::Virtual` `CallIc::DIRECT_FAST` devirtualization for `final` / `private` / `final`-class virtual methods (shared `fast_call_block`).
- **Measured Impact**: `Json` **56.9×** (`2,851.9 ms → 50.15 ms`), `CD` **65.3×** (`60.37 ms`), `DeltaBlue` **120.6×** (`11.44 ms`), `Havlak` **102.6×** (`309.98 ms`), plus 2–4% interpreter/WASI gains across macro workloads.

#### P1.6 — Inline Uncontended Thin-Lock Fast Path on `ObjectHeader::mark_word`
- **Files**: [`ristretto_jit/src/fast/compiler/pipeline.rs`](../../ristretto_jit/src/fast/compiler/pipeline.rs), [`ristretto_jit/src/fast/compiler/dispatch.rs`](../../ristretto_jit/src/fast/compiler/dispatch.rs), [`ristretto_vm/src/fast_jit/monitor.rs`](../../ristretto_vm/src/fast_jit/monitor.rs), `ristretto_gc` (`ObjectHeader` mark-word bit layout).
- **Changes**:
  - Reserve thin-lock state bits in `ObjectHeader::mark_word` (unlocked / thin-locked with thread ID + short recursion count / inflated).
  - Emit an inline uncontended CAS (`atomic_cas`) on `monitorenter` / `ACC_SYNCHRONIZED` entry and inline store/decrement on exit; fall back to `jit_fast_monitorenter`/`monitorexit` only on contention, recursion overflow, or inflated monitors.
  - Lift the `ACC_SYNCHRONIZED` inlining ban in `pipeline.rs:121` once inline thin-lock emission works inside inlined frames.
- **Expected Impact**: `SciMark_MonteCarlo` `0.32% → ~7–12%` (**~25–35×**, reaching/beating OpenJDK C1's `6.1%`!).

---

### Stage 1 (Phase 2) — Tier-1 Cranelift Polish + Borrowed Sync-Intrinsic ABI (**COMPLETED**)
**Status**: **Implemented & Verified (`342/342` native+WASI + `19/19` profile runs passed, `0` failures)** | **Measured Overall Geomean**: **`20.64% → 24.71%`** (**+19.7% faster**, `5` benchmarks ≥ 50% of OpenJDK 25 C2, `SciMark_SOR` **105% of OpenJDK C1**, median peak RSS `130.4 → 125.0 MiB`) | **Deopt Required**: None

> **Stage 1 Measured Outcome (100% Generic Tier-1 Architecture)**:
>
> | Category | Phase 1 vs. C2 | Stage 1 Actual vs. C2 | Speedup | Notable Wins |
> |---|---:|---:|---:|---|
> | AWFY Micro (9) | 24.77% | **27.80%** | **1.12×** | `Towers` 1.56×, `Sieve` 1.33× (**62.8% C2**), `Bounce` 1.17× |
> | AWFY Macro (5) | 11.20% | **15.20%** | **1.36×** | `Json` **2.02×**, `DeltaBlue` 1.49×, `Havlak` 1.20×, `CD` 1.15× |
> | SciMark 2.0 (5) | 27.38% | **32.53%** | **1.19×** | `SciMark_SparseMatMult` 1.67× (**62.0% C2**), `SciMark_LU` 1.39×, `SciMark_SOR` 1.14× (**68.1% C2 / 104% C1**) |
> | **Overall Geomean (19)** | **20.64%** | **24.71%** | **1.20×** | **5 benchmarks ≥ 50% C2** (`Mandelbrot`, `SciMark_SOR`, `Sieve`, `SciMark_SparseMatMult`, `SciMark_FFT`) |
> | Median Peak RSS | 130.43 MiB | **124.99 MiB** | **-4.2%** | Lower memory footprint alongside deeper cross-bootstrap inlining |

All optimizations remain 100% generic (zero method-specific VM intrinsic hardcoding in `ristretto_jit`, zero OS signal-handler/VEH dependencies, full `wasm32-wasip3` parity):

#### S1.1 — Borrowed-Reference Sync-Intrinsic ABI (`IntrinsicMethod::SyncBorrowed`)
- **Files**: [`ristretto_classloader/src/gc_object.rs`](../../ristretto_classloader/src/gc_object.rs), [`ristretto_types/src/intrinsic.rs`](../../ristretto_types/src/intrinsic.rs), [`ristretto_macros/src/intrinsic.rs`](../../ristretto_macros/src/intrinsic.rs), [`ristretto_intrinsics/build/registry.rs`](../../ristretto_intrinsics/build/registry.rs), [`ristretto_vm/src/fast_jit/intrinsics.rs`](../../ristretto_vm/src/fast_jit/intrinsics.rs), [`ristretto_vm/src/thread/execution.rs`](../../ristretto_vm/src/thread/execution.rs).
- **Changes**:
  - Introduce a safe, zero-cost borrowed handle type (`BorrowedObject<'a>`, `BorrowedValue<'a>`, `BorrowedReturn`) in `ristretto_classloader` backed by caller-rooted flat `ObjectHeader` pointers (`Copy`, zero `Arc<GarbageCollector>` clones, zero `GlobalRootSlot` insert/swap/remove).
  - Add opt-in `IntrinsicMethod::SyncBorrowed` / `FastSyncBorrowed` support in `#[intrinsic_method(...)]` so hot sync intrinsics (`System.arraycopy`, `Object.getClass` fast path, `Object.hashCode`, `System.identityHashCode`, `System.nanoTime`, `System.currentTimeMillis`, etc.) execute with **zero `Arc<Thread>`, zero `Arc<GarbageCollector>`, zero `GlobalRoots`, and zero 240-byte `Parameters` moves** across JIT, Native Interpreter, and WASI.
- **Expected Impact**: Generic sync-intrinsic call overhead drops `~45 ns → ~5 ns` (`Json` `50 ms → ~25–30 ms` with zero JIT hardcoding; speeds up WASI/`-Xint` too).

#### S1.2 — Lightweight / Leaf Method Prologues & Conditional Context Loads
- **Files**: [`ristretto_jit/src/fast/compiler/pipeline.rs`](../../ristretto_jit/src/fast/compiler/pipeline.rs).
- **Changes**:
  - Track method capabilities during `precount_method`: `has_loops`, `has_allocs`, `has_ref_stores`, `has_calls`, `has_throws`, `shadow_capacity`.
  - Load `safepoint_flag_ptr`, `satb_active_ptr`, `card_table_bias`, `arena_base`, `arena_len` **only** when the method actually uses them (eliminates up to 5 memory loads & 5 live registers in leaf/arithmetic methods).
  - Record `this` (local 0 on non-static methods) as known non-null at method entry (`invokevirtual`/`invokespecial`/`invokeinterface` already threw NPE on null receiver).
  - **Leaf-Frame Elision (including cold-only-throw leaves)**: Methods with `!has_calls && !has_allocs && !has_loops && !is_synchronized` skip `FastShadowFrame` stack allocation, 8 prologue stores, `shadow_frame_top` link/unlink, and `call_depth` manipulation on the hot path, lazily populating & linking `FastShadowFrame` only on cold exception blocks so stack traces remain 100% exact.
- **Expected Impact**: `Towers`, `List`, `Permute`, `Queens`, and all small getters/setters (`+40–100%`).

#### S1.3 — Single-Load `CallIc` + Flat Vtable/Itable + Deeper Static/Final Inlining
- **Files**: [`ristretto_jit/src/fast/abi.rs`](../../ristretto_jit/src/fast/abi.rs), [`ristretto_jit/src/fast/compiler/calls.rs`](../../ristretto_jit/src/fast/compiler/calls.rs), [`ristretto_jit/src/fast/compiler.rs`](../../ristretto_jit/src/fast/compiler.rs), [`ristretto_vm/src/fast_jit/invoke.rs`](../../ristretto_vm/src/fast_jit/invoke.rs).
- **Changes**:
  - Replace the 5-atomic-load `CallIc` seqlock (`state`, `epoch0`, `tid`, `fn_ptr`, `epoch1`) with a single `Acquire` pointer load to an immutable retired-on-redefine `CallIcSnapshot` (1 atomic load + plain loads, zero trailing epoch check).
  - Add a **flat per-`Class` vtable & compact itable** indexed by `ObjectHeader::type_id` (updated atomically when methods compile) so `CallIc::MEGAMORPHIC` dispatches via 2 plain memory loads + `call_indirect` directly in JIT code without FFI/`RwLock`.
  - Raise `MAX_INLINE_DEPTH` from `2` to `6` with a size-tiered budget (`≤ 40` bytecodes up to depth 6; `≤ 200` bytecodes up to depth 3; total caller budget `1,200` instructions).
- **Expected Impact**: `Towers` (`5.6% → ~30–40%`), `Richards`, `DeltaBlue`, `CD`, `Havlak`, `Bounce`.

#### S1.4 — Relaxed Strip-Mined Loop Safepoints, `MemFlags::readonly()`, Dominator Null-Check & Counted-Loop RCE
- **Files**: [`ristretto_jit/src/fast/compiler/dispatch.rs`](../../ristretto_jit/src/fast/compiler/dispatch.rs), [`ristretto_jit/src/fast/compiler/array_alloc.rs`](../../ristretto_jit/src/fast/compiler/array_alloc.rs), [`ristretto_jit/src/fast/compiler/fields.rs`](../../ristretto_jit/src/fast/compiler/fields.rs).
- **Changes**:
  - Mark immutable `ObjectHeader::aux` (array length), `ObjectHeader::type_id`, and `ACC_FINAL` non-volatile instance fields (outside `<init>`) with `MemFlags::trusted().with_readonly()` so Cranelift's e-graph GVN/LICM automatically CSEs and hoists them out of loops.
  - Replace `atomic_load(Acquire)` on `safepoint_flag_ptr` at every backedge with a relaxed load (plus strip-mined countdown every 1,024 iterations on counted loops), removing the compiler memory barrier blocking Cranelift LICM.
  - Propagate `known_non_null`, `known_array_length`, and `known_type_id` (`boolean[]` vs `byte[]` for `bastore` in `Sieve`/`Queens`) along the CFG dominator tree instead of clearing at every block boundary.
  - Add **counted-loop Range-Check Elimination (RCE)** for canonical `for (int i = start; i < end; i += step)` loops via a pre-loop guard `(start >= 0 && end <= arr.length)` choosing a fast unchecked loop body vs. the standard checked loop (**zero deoptimization needed**).
- **Expected Impact**: `NBody` (`19% → ~55–65%`), `SciMark_LU` (`21% → ~45–55%`), `SciMark_SOR` (`59% → ~85%`), `SciMark_SparseMatMult` (`35% → ~65%`), `Sieve` (`45% → ~70%`), `Mandelbrot` (`74% → ~90%`).

---

### Stage 2 — Cold Startup & Lazy Zero-Copy Class Loading (**COMPLETED**)
**Status**: **Implemented & Verified** (1,755 `ristretto_classfile` + 443 `ristretto_classloader` + `ristretto_jimage` + `ristretto_types` + `fast_jit` 4/4 passing; `fast_jit` debug test runtime dropped **3.6×** from `109.6s → 30.1s`; peak RSS dropped `~7–22 MiB` across benchmarks)
- **S2.1 Compile-time static intrinsic registry**: Replaced `MethodRegistry::new`'s runtime `LazyLock` double-`AHashMap` build (5,843 inserts) with compile-time sorted `&'static [(&'static str, IntrinsicMethod<T>)]` tables in `.rodata` per Java release family (`StaticIntrinsicRegistry`, zero startup heap allocation, O(log N) binary search).
- **S2.2 Single-pass `jimage` package indexing & shared `JImage` handle**: Added `ristretto_jimage::Image::package_modules()` deduplicating `parent_offset` integers directly against the string table (eliminating 35,000 `EntryInfo` allocations and full sorting) and shared the cached `Arc<ristretto_jimage::Image>` with `SystemModuleFinder` and `ModuleDescriptorCache`.
- **S2.3 Lazy method tables, zero-clone line/exception tables, lazy descriptor parsing, & inline boundary bitset**: Deferred `instruction_offsets` / `instruction_indices` / `branch_targets` and `(parameters, return_type)` construction behind `OnceLock` (validating grammar eagerly via zero-allocation `FieldType::validate_method_descriptor`), eliminated eager `line_numbers`/`exception_table` clones, and replaced `Attribute::Code` boundary `Vec` + binary search with a stack-allocated 64-byte `BoundaryBitset`.
- **S2.4 Startup-aware tiered JIT thresholds & startup benchmark suite**: Avoided eager compilation of loop-free `main`/`run` and raised cold JDK method compilation thresholds (`32` with loops / `128` without), plus added [`startup/`](startup/), [`run_startup_benchmarks.py`](run_startup_benchmarks.py), [`results/startup_results.json`](results/startup_results.json), and [`results/graphs/startup_comparison.svg`](results/graphs/startup_comparison.svg).
- **Measured Cold Startup Progression (Median Wall-Clock ms)**:

| Benchmark | Native JIT | Native `-Xint` | WASI (`wasm32-wasip3`) | OpenJDK 25 C2 (Ref) |
|---|---:|---:|---:|---:|
| `HelloWorld` | `294.3 →` **`166.2 ms`** (**1.77×**) | `119.0 →` **`91.1 ms`** (**1.31×**) | `204.1 →` **`183.6 ms`** (**1.11×**) | 30.1 ms |
| `ClassLoadBurst` | `3,432.8 →` **`1,542.5 ms`** (**2.23×**) | `514.5 →` **`462.5 ms`** (**1.11×**) | `1,080.4 →` **`1,048.3 ms`** | 52.9 ms |
| `StartupToFirstIter` | `420.6 →` **`327.0 ms`** (**1.29×**) | `135.6 →` **`105.9 ms`** (**1.28×**) | `232.0 →` **`207.6 ms`** (**1.12×**) | 31.2 ms |

---

### Stage 3 — Register-Based Bytecode VM (Tier 0 for WASI, `-Xint`, Startup & Profiling) (**COMPLETED**)
**Status**: **Implemented & Verified (`171/171` WASI + Native `-Xint` + OpenJDK `-Xint` runs passed, `0` failures; 4/4 `reg_vm` unit tests, 5× consecutive `reg_vm` parity runs, `fast_jit` 4/4 in `21.6s`, `monitors` 5/5, `gc_references` 3/3)** | **Measured WASI Geomean**: **`3.31% → 9.24%`** (**2.79×** faster) | **Measured Native `-Xint` Geomean**: **`6.08% → 11.30%`** (**1.86×** faster) | **WASI vs. Native Interp**: **`81.8%`**
- **Zero-`unsafe` Register VM (`ristretto_vm/src/reg_vm/`)**: Single-pass lazy CFG verifier and virtual-stack register lowerer (`lower.rs`) emitting compact 3-address `RegOp` instructions (`ir.rs`) with zero-cost local aliasing, constant folding (`IaddConst`/`IsubConst`, `IfIcmp*Const`), destination forwarding into `*store`, loop superinstruction fusion (`IincGoto`, `IincIfIcmp*`), pre-decoded switches, parallel-copy cycle-safe canonicalization, and exact pre-op `SyncEntry` materialization side-tables.
- **Flat GC-Rooted Register Window & In-Loop Dispatch (`exec.rs`)**: Contiguous per-thread `RegWindow` (`regs: Vec<FrameValue>`, `frames: Vec<RegFrameEntry>`) scanned directly by `FrameRootScanner`, executing monomorphic `RegCallIcTarget` Java-to-Java calls/returns, direct flat array/field/TLAB/type-check operations, and borrowed `SyncFast`/`AsyncFast` intrinsics (including `Double.doubleToRawLongBits`/`longBitsToDouble`, `Float.floatToRawIntBits`/`intBitsToFloat`, `System.arraycopy`) without per-call `FrameState` allocations or `GlobalRoots` refcounting, plus built-in `RegProfile` (`invocations`, `backedges`, bimorphic receiver profiles) ready for Stage 4 Tier-2 speculative JIT.
- **Measured Stage 3 WASI, Native `-Xint`, & Cold Startup Progression**:

| Metric | Before Stage 3 | Stage 3 Actual | Speedup | Notable Wins |
|---|---:|---:|---:|---|
| **WASI (`wasm32-wasip3`) Geomean vs. `-Xint`** | 3.31% | **9.24%** | **2.79×** | `Mandelbrot` **29.3%**, `SparseMatMult` **23.6%**, `FFT` **22.8%**, `LU` **22.0%**, `SOR` **20.4%**, `Sieve` **19.9%** |
| **Native `-Xint` Geomean vs. OpenJDK `-Xint`** | 6.08% | **11.30%** | **1.86×** | `Mandelbrot` **40.5%**, `SparseMatMult` **33.5%**, `FFT` **32.4%**, `SOR` **31.4%**, `LU` **31.2%**, `Sieve` **28.6%** |
| **Cold Startup `ClassLoadBurst` (WASI)** | 1,048.3 ms | **642.1 ms** | **1.63×** | Lower cold-code interpretation cost across 120+ `java.base` classes |
| **Cold Startup `ClassLoadBurst` (JIT / `-Xint`)** | 1,542.5 / 462.5 ms | **1,129.8 / 373.1 ms** | **1.37× / 1.24×** | Combined with Stage 2: **3.04×** faster JIT class-load startup vs. Stage 1 |
| **Cold Startup `HelloWorld` (JIT)** | 166.2 ms | **156.1 ms** | **1.06×** | Combined with Stage 2: **1.89×** faster than Stage 1 (`294.3 ms`) |

---

### Stage 4 — Background Tier-2 Cranelift with Register-VM Deoptimization, CHA, OSR & Escape Analysis (**COMPLETED**)
**Status**: **Implemented & Verified (`171/171` native JIT + `19/19` profile runs passed, `0` failures; 190/190 `ristretto_jit` lib + 21/21 `fast_compiler` + 12/12 `jit::tests` + 2/2 `tier2_jit` + 4/4 `fast_jit` + 3/3 `reg_vm` + 5/5 `monitors` + 3/3 `gc_references` passing; 0 Clippy warnings on native & `wasm32-wasip3`)** | **Measured Overall Geomean**: **`24.71% → 32.4%` of OpenJDK 25 C2** (**1.31×** faster vs. Stage 1, **13.9×** faster vs. baseline; **`65.3%` of OpenJDK 25 C1**, beating C1 outright on `SciMark_MonteCarlo` **224.5%**, `Queens` **129.8%**, `Bounce` **121.7%**, and `SciMark_SOR` **104.0%**) | **7/19 benchmarks ≥ 50% of OpenJDK C2** (`Permute` **72.4%**, `Mandelbrot` **72.0%**, `SciMark_SOR` **68.4%**, `Sieve` **64.0%**, `SciMark_FFT` **58.1%**, `SciMark_SparseMatMult` **57.2%**, `Queens` **53.1%**)
- **Class Hierarchy Analysis (CHA) & Per-Method Targeted Invalidation (`ristretto_vm/src/jit/cha.rs`, `ristretto_jit`)**: Tracks linked subclasses and interface implementors with exact per-method dependency sets (`ChaRegistry::dependents`), devirtualizing unique virtual/interface calls into `CallIc::DIRECT_FAST` and `InlineCalleeKind::ChaSpeculative` with zero collateral invalidation. Speculative CHA sites check a single per-function `FastIcTable::cha_valid` flag once per unique receiver SSA value and exit cleanly via one-way `DEOPT_TRAP` (eliminating cold-call diamond merges across repeated calls on the same receiver).
- **Background Tier-2 Speculative Recompilation + Profile-Guided Monomorphic/Bimorphic Inlining (`ristretto_vm/src/jit.rs`, `ristretto_jit/src/fast/compiler/calls.rs`)**: Lazy background `"ristretto-jit-t2"` worker thread compiles hot methods with expanded inline budgets (`max_inline_depth = 6`, `900` instructions) using Stage-3 `RegProfile` + Tier-1 `CallIcPic` receiver `type_id` profiles, emitting 1-/2-way `readonly` `type_id` inline dispatch with exact dynamic fallback and caller `CallIc` target redirection (`invalidate_target_addr`).
- **Register-VM Deoptimization (`ristretto_vm/src/fast_jit/deopt.rs`) & Hot-Loop OSR (`ristretto_jit/src/fast/compiler/pipeline.rs`, `ristretto_vm/src/thread/execution.rs`)**: `jit_fast_deopt_trap` roots every live managed object before crossing any GC safepoint, reconstructs exact outer→inner JVM frames (using CFG forward local-type analysis and backward reference liveness), hides the deoptimizing JIT frame from stack traces, and resumes to completion in the Stage-3 Register VM; hot interpreted loops (`≥ 4,096` backedges, including `<clinit>`) promote directly into native OSR entries (`FastCompiler::compile_osr`).
- **Intraprocedural Escape Analysis (`ristretto_jit/src/fast/compiler/ea.rs`) + Tail Self-Recursion Elimination & Bounded Self-Inlining**: Elides `monitorenter`/`monitorexit` and inlined `synchronized` locks on non-escaping allocations (`SciMark_MonteCarlo` **2.45×** → **224.5% of OpenJDK C1**), scalar-replaces `NoEscape` objects (`≤ 24` non-volatile fields) directly into GC-rooted Cranelift SSA variables, eliminates direct tail self-calls with a `StackOverflowError`-safe depth guard (`4096`) and cooperative safepoint poll, and performs bounded 1-level direct self-recursion inlining (`Permute` **2.02×** → **72.4% of C2**, `List` **2.25×**, `Queens` **1.42×**).
- **Measured Stage 4 Native JIT Progression**:

| Category | Stage 1 vs. C2 | Stage 4 Actual vs. C2 | Speedup | Stage 4 vs. C1 | Notable Wins vs. Stage 1 |
|---|---:|---:|---:|---:|---|
| AWFY Micro (9) | 27.80% | **39.9%** | **1.44×** | 65.4% | `List` **2.25×**, `Permute` **2.02×** (**72.4% C2**), `NBody` **1.98×**, `Bounce` **1.88×** (**122% C1**), `Queens` **1.42×** (**130% C1**) |
| AWFY Macro (5) | 15.20% | **18.8%** | **1.24×** | 43.2% | `CD` **1.71×**, `Havlak` **1.25×**, `Richards` **1.22×**, `Json` **1.17×** |
| SciMark 2.0 (5) | 32.53% | **38.5%** | **1.18×** | **98.7%** | `SciMark_MonteCarlo` **2.45×** (**225% C1**), `SciMark_SOR` **68.4% C2** (**104% C1**) |
| **Overall Geomean (19)** | **24.71%** | **32.4%** | **1.31×** | **65.3%** | **7/19 ≥ 50% C2**, **4/19 beating OpenJDK C1**, **0 regressions** |

---

### Stage 5 — Optional Startup Snapshots (CDS + Wizer & WASI AOT) (**COMPLETED**)
**Status**: **Implemented & Verified (`cds::tests` 1/1, `cds_archive` 2/2, `fast_jit` 4/4, `ristretto_java` 34/34 passing; 0 Clippy warnings on native & `wasm32-wasip3 --features wasi-snapshot`; `wasi_snapshot_bench.wasm` verified on Wasmtime 51)** | **Cold `HelloWorld` JIT + CDS**: **`294.3 → 89.4 ms`** (**3.29×** faster than Stage 1, **1.75×** faster than Stage 3) | **Cold `HelloWorld` `-Xint` + CDS**: **`83.1 ms`** | **Cold `HelloWorld` WASI AOT + CDS**: **`139.5 ms`** (**1.46×** faster than Stage 1)
- **S5.1 Native & WASI Class Data Sharing (CDS) Archive (`ristretto_vm/src/cds.rs`, `ristretto_classloader/src/class_path_entry/image.rs`, `ristretto_java`)**:
  - Versioned, JDK-fingerprinted (`lib/modules` size + mtime + `java_version`), FNV-1a 64-bit checksum-verified `RCDS` v1 binary archive persisting: (1) pre-indexed `jimage` package-to-module tables, (2) pre-resolved boot JPMS `ResolvedConfiguration` & system module descriptors, and (3) a contiguous bootstrap classfile payload blob with O(1) slice lookups and parallel background `ClassFile::from_bytes` pre-parsing on native.
  - Added `ConfigurationBuilder::{class_data_archive, share_mode}`, `ShareMode::{Off, Auto, On, Dump}`, `VM::dump_class_data_archive`, and `-Xshare:{off,auto,on,dump}` + `-XX:SharedArchiveFile=<path>` CLI flags in `ristretto_java` (safe rejection under `ShareMode::On`, transparent cold-start fallback under `ShareMode::Auto`).
  - Added `Compiler::set_bootstrapping` during `VM::initialize()` so one-shot `System.initPhase1..3` bootstrap code runs cleanly on the Stage-3 Register VM without paying synchronous Cranelift compilation latency before `main()` starts.
- **S5.2 WASI Wizer Snapshot Runner & AOT Precompilation (`ristretto_vm/examples/wasi_snapshot_bench.rs`, `ristretto_vm/Cargo.toml`, `benchmarks/standard/run_startup_benchmarks.py`)**:
  - Added opt-in `wasi-snapshot` feature and `wasi_snapshot_bench` example exporting `wizer.initialize` / `wizer-initialize` plus `VM::invoke_class_main` so Wizer-snapshotted WASI modules jump directly from linear memory into any target `MAIN_CLASS`.
  - Extended `run_startup_benchmarks.py` and `startup_comparison.svg` to measure `ristretto-jit-cds`, `ristretto-int-cds`, and `ristretto-wasi-aot` (`wasmtime compile` `.cwasm` + CDS archive).
- **Measured Stage 5 Cold Startup Progression (Median Wall-Clock ms, 5 Cold Process Launches)**:

| Benchmark | Stage 1 JIT | Stage 3 JIT | Stage 5 JIT + CDS | Stage 5 `-Xint` + CDS | Stage 5 WASI AOT + CDS | OpenJDK 25 C2 (Ref) |
|---|---:|---:|---:|---:|---:|---:|
| `HelloWorld` | 294.3 ms | 156.1 ms | **89.4 ms** (**3.29×**) | **83.1 ms** (**1.43×**) | **139.5 ms** (**1.46×**) | 29.9 ms |
| `ClassLoadBurst` | 3,432.8 ms | 1,129.8 ms | 1,506.4 ms (**2.28×**) | **342.3 ms** (**1.50×**) | **584.4 ms** (**1.85×**) | 54.0 ms |
| `StartupToFirstIter` | 420.6 ms | 304.2 ms | **261.2 ms** (**1.61×**) | **94.2 ms** (**1.44×**) | **151.8 ms** (**1.53×**) | 31.4 ms |

---

## 4. Measured Multi-Stage Performance Trajectory

| Metric | Baseline | Phase 1 (PR #1327) | Stage 1 (PR #1328) | Stages 2–3 (PRs #1329, #1331) | Stage 4 (PR #1332) | Stage 5 (CDS + WASI AOT/Wizer) |
|---|---:|---:|---:|---:|---:|---:|
| **Native JIT Geomean vs. C2** | 2.3% | 20.6% | 24.7% | 24.7% | **32.4%** *(65.3% of C1)* | **32.4%** |
| **Native JIT Floor (Min of 19)** | 0.06% | 5.6% | 5.6% | 5.6% | **9.9%** (`Towers`) | **9.9%** |
| **WASI (`wasm32-wasip3`) vs. `-Xint`** | — | 3.3% | 3.3% | **9.24%** *(2.79×)* | 9.24% | **9.24%** |
| **Native `-Xint` vs. OpenJDK `-Xint`** | — | 6.1% | 6.1% | **11.30%** *(1.86×)* | 11.30% | **11.30%** |
| **Cold Startup `HelloWorld` (JIT / `-Xint` / WASI)** | 294 / 119 / 204 ms | 294 / 119 / 204 ms | 294 / 119 / 204 ms | 156 / 91 / 184 ms | 156 / 91 / 184 ms | **89.4 / 83.1 / 139.5 ms** (**3.29× / 1.43× / 1.46×**) |

---

## 5. Verification & Regression Gates for Every Optimization PR

1. **Differential Conformance**: Run `python3 docs/conformance/matrix.py` (and `--scorecard`) — all **1,609** JVMS/JLS/API/JNI/CLI cases must remain green in both `int` and `jit` modes across Java 8–25.
2. **GC & Zero-STW Integrity**: Verify `ristretto_vm` JIT tests (`cargo test -p ristretto_jit -p ristretto_vm`) and `benchmarks/gc` stall audit (no increase in `make_room_recovery` or `handshake_self_scan` stalls, no missed SATB/card barriers).
3. **WASM Compatibility**: Verify `cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example standard_bench` stays clean.
4. **Standard Benchmark Progression**: Re-run `benchmarks/standard/run_openjdk_comparison.py --mode native` (plus `--mode profile`), regenerate SVGs via `plot_openjdk_comparison.py` and `PERFORMANCE.md` via `render_performance_md.py`, and confirm the measured speedup matches the targeted bottleneck without regressions on other benchmarks.
