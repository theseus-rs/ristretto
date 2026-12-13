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

### Phase 2 — Eliminate Structural Per-Call & Per-Loop Overhead in Tier-1 Cranelift
**Estimated Effort**: ~3–4 weeks | **Projected Overall Geomean**: **`~30% → ~46–54%`** | **Deopt Required**: None

Once the 6 cliffs are eliminated, the remaining gap between Ristretto (`~30%`) and OpenJDK C2 (`100%`) comes from per-call, per-dispatch, and per-loop IR overhead directly visible in our code audit:

#### P2.1 — Lightweight / Leaf Method Prologues & Conditional Context Loads
- **Files**: [`ristretto_jit/src/fast/compiler/pipeline.rs`](../../ristretto_jit/src/fast/compiler/pipeline.rs) (lines 666–840).
- **Changes**:
  - Track method capabilities during `precount_method`: `has_loops`, `has_allocs`, `has_ref_stores`, `has_calls_or_throws`, `has_ref_roots`.
  - Load `safepoint_flag_ptr`, `satb_active_ptr`, `card_table_bias`, `arena_base`, `arena_len` **only** when the method actually uses them (eliminates up to 5 memory loads & live registers in every leaf/arithmetic method).
  - **Leaf Frame Elision**: Methods with `has_calls_or_throws == false && has_allocs == false && has_loops == false` (getters, setters, `TowersDisk.setNext`, `Vector2D` ops, `List.isShorterThan`, small math helpers) skip `FastShadowFrame` stack allocation, 8 stack stores, `shadow_frame_top` link/unlink, and `call_depth` manipulation completely!
  - **Zero-root Frame Fast Path**: Recursive methods with `shadow_capacity == 0` (e.g. `Permute.permute`, `Queens.placeQueen`, `List` primitive helpers) omit `roots_slot` initialization and root spills.
- **Expected Impact**: `List` `17.8% → ~45–55%`, `Permute` `38% → ~60–70%`, `Queens` `37% → ~55–65%`, `Towers` `+40%`, `Richards` `+25%`.

#### P2.2 — Eliminate 5 Atomic Loads per `CallIc` + Megamorphic Vtable/Itable + Deeper Inlining
- **Files**: [`ristretto_jit/src/fast/compiler/calls.rs`](../../ristretto_jit/src/fast/compiler/calls.rs) (lines 384–485), [`ristretto_jit/src/fast/compiler.rs`](../../ristretto_jit/src/fast/compiler.rs) (`MAX_INLINE_DEPTH`), [`ristretto_vm/src/fast_jit/invoke.rs`](../../ristretto_vm/src/fast_jit/invoke.rs).
- **Changes**:
  - Replace the 5-atomic-load seqlock (`state`, `epoch0`, `tid`, `fn_ptr`, `epoch1`) in `CallIc` with a single atomic pointer to an immutable retired-on-redefine inline-cache descriptor (1 relaxed/acquire pointer load on x86_64/aarch64, then plain loads of `(tid, fn_ptr)` — zero trailing epoch check!).
  - Add a **flat per-`Class` vtable & compact itable** indexed by `ObjectHeader::type_id` (populated when classes link and updated when methods compile) so megamorphic sites (`>4` receiver types, as in `DeltaBlue` `AbstractConstraint` and `Richards` `TaskState`) dispatch via 2 plain memory loads + `call_indirect` instead of falling back to async `jit_fast_invoke_slow`.
  - Raise `MAX_INLINE_DEPTH` from `2` to `6` with a bytecode-size budget (e.g., `<= 40` bytecodes unconditionally up to depth 6; `<= 260` bytecodes up to depth 3; total caller budget `1,200` instructions) so OOP getter/accessor/wrapper chains collapse cleanly.
- **Expected Impact**: `Richards` `12.7% → ~38–48%`, `DeltaBlue` `~2.5×`, `CD` `~2×`, `Havlak` `~2×`, `Bounce` `~1.8×`.

#### P2.3 — Non-Atomic Safepoint Strip-Mining, `MemFlags::readonly()`, Dominator Null-Check & Counted-Loop RCE
- **Files**: [`ristretto_jit/src/fast/compiler/dispatch.rs`](../../ristretto_jit/src/fast/compiler/dispatch.rs) (lines 64, 125–156), [`ristretto_jit/src/fast/compiler/array_alloc.rs`](../../ristretto_jit/src/fast/compiler/array_alloc.rs) (lines 57–247), [`ristretto_jit/src/fast/compiler/fields.rs`](../../ristretto_jit/src/fast/compiler/fields.rs).
- **Changes**:
  1. **Mark Immutable Header & `final` Field Loads `MemFlags::readonly()`**:
     - `arr.length` (`aux_offset`), `obj.type_id` (`type_id_offset`), and `ResolvedInstanceField.is_final` (outside `<init>`) are immutable for the lifetime of the object! Setting `.with_readonly()` lets Cranelift's built-in e-graph mid-end optimizer automatically CSE and hoist redundant length/type/final-field loads out of loops with minimal code!
  2. **Remove `atomic_load` Optimization Barrier on Backedge Safepoints**:
     - Replace `builder.ins().atomic_load(safepoint_flag_ptr)` (SeqCst compiler barrier in Cranelift!) with either:
       - **Strip-mined counted-loop polling** (poll safepoint on outer loop or every 1,024 iterations of short counted inner loops using a plain load, preserving bounded µs handshake TTSP!), OR
       - **HotSpot-style guard-page safepoint poll** (single-instruction read from a thread-local page protected via `mprotect`/`VirtualProtect` on handshake request — zero branch, zero atomic barrier!).
  3. **Dominator-Tree Fact Propagation**:
     - Upgrade `BarrierElisionState` (`compiler.rs:505`) from single-basic-block to a dominator-tree pass over the bytecode CFG so `known_non_null`, `known_array_length`, and `known_type_id` (e.g. `boolean[]` vs `byte[]` for `bastore` in `Sieve` and `Queens`!) survive across loop headers and `if` diamonds!
  4. **Counted-Loop Range Check Elimination (RCE)**:
     - Detect simple canonical bytecode loops (`for (int i = init; i < limit; i += step)` where `i` is not mutated elsewhere and `arr` is loop-invariant). Emit a pre-loop guard `(init >= 0 && limit <= arr.length)` (or split into guarded fast loop + unoptimized fallback loop — **zero deoptimization needed!**) and emit unchecked array loads/stores inside the fast loop body.
- **Expected Impact**: `Mandelbrot` `81% → ~95%`, `SciMark_SOR` `75% → ~90–105%`, `SciMark_SparseMatMult` `36% → ~65–75%`, `Sieve` `44% → ~75–85%`, `Queens` `37% → ~55–65%`, `SciMark_FFT` `+40%`, `SciMark_LU` `+50%`.

---

### Phase 3 — Profile-Guided Tier-2 Cranelift Recompilation, Escape Analysis & OSR
**Estimated Effort**: ~4–6 weeks | **Projected Overall Geomean**: **`~50% → ~62–72%`** | **Every Benchmark ≥ 35%**

This phase closes the final C1→C2 gap on `SciMark_MonteCarlo` (crucial for the **≥ 35% floor**!) and polymorphic/lambda-heavy macro workloads (`DeltaBlue`, `Richards`, `CD`, `Havlak`, `Json`):

#### P3.1 — Tier-2 Profile-Guided Recompilation & Speculative Monomorphic/Bimorphic Inlining
- **Files**: [`ristretto_vm/src/jit.rs`](../../ristretto_vm/src/jit.rs), [`ristretto_jit/src/fast/compiler/calls.rs`](../../ristretto_jit/src/fast/compiler/calls.rs), [`ristretto_jit/src/fast/compiler/pipeline.rs`](../../ristretto_jit/src/fast/compiler/pipeline.rs).
- **Design**:
  - Reuse Tier-1's already-warm `FastIcTable` (`CallIc`, `FieldIc`, `TypeCheckIc`, `IndyIc`) as zero-overhead runtime profile feedback!
  - Add a Tier-2 promotion trigger (e.g. `1,000` calls or `10,000` backedges). When promoted, recompile asynchronously on a background worker thread (never stalling mutators!) with:
    1. **Class Hierarchy Analysis (CHA)**: If an `invokevirtual` / `invokeinterface` target has exactly one loaded concrete implementation in the VM, inline it directly with zero type guard, recording a dependency invalidated via `Compiler::generation` if a subclass later overrides it.
    2. **Guarded Monomorphic/Bimorphic Inlining** (zero deopt needed!): For `CallIc` sites with 1–2 observed `type_id`s (`Vector.forEach(ForEachInterface)`, `AbstractConstraint`, `TaskState`, `RedBlackTree`), emit:
       ```
       if recv.type_id == T1 { <inlined T1.m> }
       else if recv.type_id == T2 { <inlined T2.m> }
       else { <CallIc / vtable fallback> }
       ```
    3. **Branch probability hints** (`builder.set_cold_block`) from Tier-1 edge/IC telemetry so Cranelift's block layout keeps hot paths straight-line in I-cache.
- **Expected Impact**: `DeltaBlue` `→ ~45–60%`, `Richards` `→ ~50–65%`, `CD` `→ ~45–60%`, `Havlak` `→ ~45–55%`, `Storage` `→ ~55–70%`.

#### P3.2 — Intra-Procedural Escape Analysis: Lock Elision & Scalar Replacement (SRA)
- **Files**: New `ristretto_jit/src/fast/escape.rs` pass running on inlined bytecode IR before Cranelift lowering.
- **Design**:
  - Build a lightweight intra-procedural connection graph over `new` / `IndyIc::CONSTRUCT_FAST` allocations after Tier-2 inlining:
    - **NoEscape Lock Elision**: If an allocated object never escapes the compiled method (e.g., `Random R = new Random(SEED)` inside `MonteCarlo.integrate`, or local `StringBuilder` inside `Json`), **elide all `monitorenter`/`monitorexit` and `ACC_SYNCHRONIZED` operations** on it!
    - **NoEscape Scalar Replacement (SRA)**: For non-escaping objects with fixed compile-time field offsets (including capturing `$$Lambda` closures passed into inlined `Vector.forEach`, `Vector2D`/`Vector3D` temporaries in `CD`, `Pair` / boxed `Integer` in `Havlak`/`CD`), replace the heap allocation and `getfield`/`putfield` instructions with Cranelift SSA variables! Zero TLAB allocation, zero payload zeroing, zero write barriers, zero GC pressure.
    - Note: If a cold exception/fallback path requires the object to be materialized, either materialize on the cold edge (zero deopt!) or mark the allocation `ArgEscape` when a reachable cold path escapes it.
- **Expected Impact**:
  - **`SciMark_MonteCarlo`**: `~10% → ~70–85%` of OpenJDK 25 C2 (**clears the 35% floor with huge margin**, beating OpenJDK C1 by >10×!).
  - **`CD`**, **`Havlak`**, **`DeltaBlue`**, **`Storage`**, **`Json`**: Elimination of millions of short-lived lambda & temporary-object allocations (`+30%–80%` throughput + lower GC pressure & RSS!).

#### P3.3 — On-Stack Replacement (OSR) & Uncommon-Trap Deoptimization (Polish & Warmup)
- **Files**: [`ristretto_vm/src/jit.rs`](../../ristretto_vm/src/jit.rs), [`ristretto_jit/src/fast/compiler/pipeline.rs`](../../ristretto_jit/src/fast/compiler/pipeline.rs).
- **Design**:
  - Compile OSR entry points at hot loop-header BCIs so long-running first-iteration methods tier up mid-loop without waiting for method return.
  - Add compact `(pc → bci, value-location map)` side tables to enable uncommon traps on cold never-taken guards (removing slow-path spill blocks from hot loop bodies, shrinking register pressure for `regalloc2`, and improving generated code density).

#### P3.4 — String & Compact-Byte-Array Fast Paths (`Json` & Real-World Java)
- **Files**: [`ristretto_jit/src/fast/compiler.rs`](../../ristretto_jit/src/fast/compiler.rs), `ristretto_vm/src/fast_jit/intrinsics.rs`.
- **Changes**:
  - Intrinsify `StringLatin1.equals`, `StringLatin1.indexOf`, `String.charAt` (direct compact-string `value[]` + `coder` load), and `Arrays.fill` (direct `memset` / word-fill) to maximize `Json` and general Java text workloads.

---

## 4. Projected Progression Across Phases (Per-Benchmark Model)

| Benchmark | Category | Baseline (Measured) | After Phase 1 (6 Cliffs) | After Phase 2 (Tier-1 Polish) | After Phase 3 (Tier-2 + EA) | Target |
|---|---|---:|---:|---:|---:|---|
| `Bounce` | `awfy-micro` | 4.5% | ~22% | ~45% | **~60%** | ≥ 35% |
| `List` | `awfy-micro` | 17.8% | ~20% | ~48% | **~58%** | ≥ 35% |
| `Mandelbrot` | `awfy-micro` | 81.4% | ~81% | ~92% | **~95%** | ≥ 35% |
| `NBody` | `awfy-micro` | 0.06% | ~65% | ~80% | **~85%** | ≥ 35% |
| `Permute` | `awfy-micro` | 38.0% | ~38% | ~62% | **~68%** | ≥ 35% |
| `Queens` | `awfy-micro` | 37.3% | ~38% | ~58% | **~65%** | ≥ 35% |
| `Sieve` | `awfy-micro` | 44.0% | ~44% | ~75% | **~82%** | ≥ 35% |
| `Storage` | `awfy-micro` | 0.27% | ~35% | ~50% | **~65%** | ≥ 35% |
| `Towers` | `awfy-micro` | 0.07% | ~30% | ~50% | **~60%** | ≥ 35% |
| `CD` | `awfy-macro` | 0.18% | ~20% | ~38% | **~52%** | ≥ 35% |
| `DeltaBlue` | `awfy-macro` | 0.19% | ~18% | ~38% | **~55%** | ≥ 35% |
| `Havlak` | `awfy-macro` | 0.07% | ~16% | ~35% | **~48%** | ≥ 35% |
| `Json` | `awfy-macro` | 0.20% | ~28% | ~42% | **~55%** | ≥ 35% |
| `Richards` | `awfy-macro` | 12.7% | ~18% | ~40% | **~55%** | ≥ 35% |
| `SciMark_FFT` | `scimark2` | 9.2% | ~32% | ~50% | **~58%** | ≥ 35% |
| `SciMark_SOR` | `scimark2` | 75.0% | ~75% | ~92% | **~95%** | ≥ 35% |
| `SciMark_MonteCarlo` | `scimark2` | 0.32% | ~9% | ~12% | **~75%** | ≥ 35% |
| `SciMark_SparseMatMult` | `scimark2` | 36.2% | ~36% | ~65% | **~72%** | ≥ 35% |
| `SciMark_LU` | `scimark2` | 0.43% | ~28% | ~45% | **~55%** | ≥ 35% |
| **Overall Geomean (19)** | **All 19** | **2.33%** | **~28–32%** | **~48–52%** | **~63–68%** | **≥ 50.0%** |
| **Floor (Lowest Single)** | **Min of 19** | **0.06%** | **~9%** | **~12%** | **~48%** | **≥ 35.0%** |

---

## 5. Verification & Regression Gates for Every Optimization PR

1. **Differential Conformance**: Run `python3 docs/conformance/matrix.py --scorecard` — all **1,609** JVMS/JLS/API/JNI/CLI cases must remain green in both `int` and `jit` modes across Java 8–25.
2. **GC & Zero-STW Integrity**: Verify `ristretto_vm` JIT tests (`cargo test -p ristretto_jit -p ristretto_vm`) and `benchmarks/gc` stall audit (no increase in `make_room_recovery` or `handshake_self_scan` stalls, no missed SATB/card barriers).
3. **WASM Compatibility**: Verify `cargo build --release --locked -p ristretto_vm --target wasm32-wasip3 --example standard_bench` stays clean.
4. **Standard Benchmark Progression**: Re-run `benchmarks/standard/run_openjdk_comparison.py --mode native` (plus `--mode profile`), regenerate SVGs via `plot_openjdk_comparison.py` and `PERFORMANCE.md` via `render_performance_md.py`, and confirm the measured speedup matches the targeted bottleneck without regressions on other benchmarks.
