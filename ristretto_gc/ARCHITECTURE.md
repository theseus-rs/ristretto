# Ristretto GC Architecture

`ristretto_gc` is a unified, zero-stop-the-world (zero-STW) **Generational Immix** mark-region garbage collector shared across every Ristretto target: the native JVM (interpreter and JIT), `wasm32-wasip3`, bare `wasm32-unknown-unknown` / `wasm64-unknown-unknown`, and the browser playground.

## Design Goals

- **Zero global stop-the-world pauses**: Mutators never halt simultaneously for a global rendezvous. Root scanning and SATB buffer draining use asynchronous thread-local handshakes (`HandshakeCoordinator`) that scan detached mutators immediately and service attached mutators individually at their next safepoint poll.
- **Immix mark-region allocation**: 64 KiB blocks subdivided into 256-byte lines combine bump-pointer allocation speed with opportunistic line-hole recycling, avoiding object relocation while keeping memory fragmentation bounded.
- **Zero read barriers & low-overhead write barriers**: Reads are plain loads. Reference stores use a 512-byte card-table write barrier (flat dense card table on native Unix; inline per-block cards on Wasm/Windows/Miri) paired with a 1-byte guarded Snapshot-At-The-Beginning (SATB) pre-write barrier active only during concurrent marking.
- **Uniform object representation**: A single 16-byte `ObjectHeader` serves both flat JVM objects/arrays (`TypeTable`) and Rust host objects allocated through `Gc<T>` (`GlobalRustTypes`).
- **Exact Java reference semantics**: Full 5-step `java.lang.ref` processing (`Soft` / `Weak` -> `Final` resurrection -> `Enqueue` -> `Phantom` / `PhantomRetained` -> prune & wake) governed by JVMS 2.5.3 and JLS 12.6.
- **Single codebase for Native & WebAssembly**: Native hosts drive collection concurrently on background worker threads; Wasm targets advance the identical state machine cooperatively via `step()` without requiring OS threads or shared Wasm memory.

---

## High-Level Component Map

```mermaid
flowchart TB
    subgraph Mutators["Mutator Threads / Tasks"]
        EC["ExecutionContext"]
        TLAB["#[repr(C)] Tlab<br/>(bump cursor / limit)"]
        SF["ShadowFrame chain"]
        HS["HandleStorage<br/>(lock-free chunks)"]
        SATB["Local SATB Buffer<br/>(256 entries)"]
    end

    subgraph Roots["Root & Handshake Layer"]
        HC["HandshakeCoordinator<br/>(per-mutator MutatorSlot)"]
        GR["GlobalRoots<br/>(16-way sharded)"]
        TT["TypeTable / GlobalRustTypes<br/>(lock-free paged descriptors)"]
    end

    subgraph Heap["Immix Arena & Large Object Space"]
        BLK["64 KiB Immix Blocks<br/>(8x8 KiB Green Tea pages,<br/>seen/scanned/old_line bitmaps)"]
        CT["512 B Card Table<br/>(flat dense on Unix;<br/>inline on Wasm/Win/Miri)"]
        LOS["Large Object Space (LOS)<br/>(Arena coalescing spans +<br/>External LOS fallback)"]
    end

    subgraph Collector["GarbageCollector State Machine"]
        CYC["Idle -> Preparing -> RootScan -> Marking -> Remark -> RefProcess -> Sweeping -> Finishing"]
        WL["Dual-Lane Work Pool<br/>(Lane 1: per-worker 8 KiB PageFifoRing<br/>Lane 2: LOS / Array Slices / Cards / Rust)"]
        PC["PacingController, DATAS & IHOP<br/>(EWMA + variance, dynamic tenuring,<br/>IHOP old-gen trigger, soft heap target)"]
        RP["5-Step Java Reference Processor<br/>(Soft/Weak, Final, Enqueue, Phantom)"]
        WRK["Native Worker Pool (1..=8)<br/>or Cooperative Wasm step()"]
    end

    EC --> TLAB
    EC --> SF
    EC --> HS
    EC --> SATB
    TLAB -->|"bump alloc / hole scan"| BLK
    TLAB -->|"size > 16 KiB"| LOS
    HC -->|"async per-thread scan"| SF
    HC -->|"async per-thread scan"| HS
    HC -->|"drain"| SATB
    CYC --> HC
    CYC --> GR
    CYC --> CT
    CYC --> WL
    CYC --> PC
    CYC --> BLK
    CYC --> LOS
    CYC --> RP
    BLK --> TT
    WRK --> CYC
```

### Source Module Inventory (`ristretto_gc/src/`)

| Module | Responsibility |
|---|---|
| `header.rs` | 16-byte `ObjectHeader`, `HeapRef`, `FlatObjectKind`, lock-free paged `TypeTable` with precomputed inline 64-word `CompiledTypeEntry` pointer bitmaps, and process-global `GlobalRustTypes` / `RustTypeDescriptor`. |
| `arena.rs`, `arena/{block,cards,los}.rs` | 64 KiB Immix 2,048 B `BlockHeader` (8 × 8 KiB Green Tea marking pages, double-buffered line bitmaps, `old_line_bitmap` for `GEN_MIXED`, `obj_start_bitmap`, `mark_bitmap`, `scanned_bitmap`, lazy `DropList`), 512 B card table (asymmetric pre-handshake clearing), coalescing Arena LOS, External LOS, and Native `mmap` / Wasm slab backends. |
| `simd.rs` | Pure stable `std::arch` SIMD scanning kernels (runtime-dispatched x86-64 AVX-512F+BW+VL / AVX2 / SSE2, AArch64 NEON, Wasm `simd128`, scalar/Miri fallback) for 8 KiB page diffs, 64-word sweep cleanup, bulk dirty-card scanning, `ReferenceArray` non-null filtering, and inline instance pointer bitmaps. |
| `tlab.rs` | `#[repr(C)] Tlab` bump-pointer allocator, `ExecutionContext` lifecycle (`with`, `scope`, `detach_while`), and JIT/interpreter TLAB sync and slow-path allocation bridges. |
| `handshake.rs` | Zero-STW `HandshakeCoordinator`, Dekker-ordered `MutatorSlot` state machine (`DETACHED` / `ATTACHED` / `SCANNING`, `acknowledge_self_with_epoch`), nested `AttachToken`, `FrameRootScanner`, per-mutator TTSP histograms, and local SATB buffers. |
| `handles.rs` | `ShadowFrame` (`#[repr(C)]`), lock-free bump-allocated `HandleStorage` / `HandleScope` / `ScopedHandle`, and 16-way sharded `GlobalRoots` (`GlobalRootSlot`). |
| `collector.rs`, `collector/{allocation,barriers,marking,references,sweep,types,verify,worklist}.rs` | `GarbageCollector`, `CycleStage` state machine, Green Tea 8 KiB page marking, dual-lane lock-free FIFO work-stealing pool (`PageFifoRing` + Lane 2 chunks), `GEN_MIXED` parallel sweeping, 5-step Java reference processor, SATB + card-table write barriers, opt-in heap-invariant verifier (`verify.rs`), and OOM recovery. |
| `pacing.rs` | ZGC/Go EWMA + variance adaptive pacing, smooth Go-style proportional mutator assist, clockless bare-Wasm fallback, and .NET DATAS dynamic soft heap target, RSS trimming, and dynamic `active_worker_target` sizing. |
| `histogram.rs`, `config.rs`, `diagnostics.rs`, `clock.rs`, `pause_recorder.rs` | Zero-alloc 100-bucket log-linear `LatencyHistogram`, 64-entry `CycleSummaryRing` for JFR/telemetry, `Configuration` / `ConfigurationBuilder`, `Statistics`, allocation-free `Diagnostics`, monotonic clock abstraction, and feature-gated cross-platform `PauseRecorder`. |
| `gc.rs`, `root_guard.rs` | Rust `Gc<T>` smart pointer (`Owner::Root` via `triomphe::Arc` vs `Owner::Edge` with SATB deletion barrier) and RAII `GcRootGuard<T>`. |
| `cell.rs` | Managed `cell::RwLock<T>` guards with thread-local `GUARD_DEPTH` tracking and automatic mutation barrier publication on write-guard drop. |
| `weak.rs`, `finalizer.rs` | `ReferenceKind` (`Soft`, `Weak`, `Final`, `Phantom`, `PhantomRetained`), `GcWeak<T>`, `FlatWeak`, and `Finalize` trait. |
| `identity.rs`, `sync.rs`, `trace_owner.rs`, `trace_impls.rs` | Monotonic non-reused 64-bit `ObjectId` (TLS batch of 64), cross-target locks, `TraceOwner`, and standard `Trace` implementations. |

---

## Object Header & Type Metadata

Every heap object — whether a flat JVM instance/array or a Rust `Gc<T>` payload — begins with a 16-byte `#[repr(C, align(16))]` `ObjectHeader` (`HEADER_SIZE = 16`, `GRANULE_SIZE = 16`). Payloads start immediately at `header + 16`, guaranteeing 16-byte alignment for all objects.

```
Byte:   0                   8          12         16
       +-------------------+----------+----------+---------------------+
       | mark_word (u64)   | type_id  | aux      | payload (16B align) |
       | AtomicU64         | (u32)    | (u32)    | ...                 |
       +-------------------+----------+----------+---------------------+
```

### `mark_word` Bit Layout

Immix is non-moving, so no relocation forwarding or pinning bits are required. Object liveness marks live in the enclosing block's dedicated `mark_bitmap` rather than dirtying object headers during concurrent marking.

| Bits | Constant | Meaning |
|---|---|---|
| `0..2` | `FULL_MARK_MASK` | Compatibility mark color field (`MARK_COLOR_A` / `MARK_COLOR_B`). |
| `2` | `OLD_BIT` | Object has been promoted to the old generation (`GEN_OLD`). |
| `3` | `LOS_BIT` | Object resides in the Large Object Space (Arena LOS or External LOS). |
| `4` | `RUST_KIND_BIT` | `0` = flat JVM object/array (`TypeTable`); `1` = Rust `Gc<T>` (`GlobalRustTypes`). |
| `5` | `HAS_DROP_BIT` | Requires `Finalize` / `Drop` / `HeapOwner` teardown when swept. |
| `6` | `IS_REFERENCE_BIT` | Instance of a `java.lang.ref.Reference` subclass. |
| `7` | `HANDLE_REGISTERED_BIT` | Registered in the cold handle index (must be unlinked on sweep). |
| `8` | `REF_ENQUEUED_BIT` | Flat `Reference` instance has been enqueued to `pending_refs`. |
| `9` | `REF_CLEARED_BIT` | Flat `Reference` referent has been cleared by the collector. |
| `10..12` | `AGE_MASK` | 2-bit survival age (`0..=3`). |
| `12..14` | `LOCK_MASK` | Monitor state (`00` unlocked, `01` thin lock, `10` inflated, `11` reserved). |
| `14` | `HASH_BIT` | Bits `16..64` hold an initialized identity hash / `ObjectId`. |
| `15` | `EXTERNAL_LOS_BIT` | Allocated via `std::alloc` outside the contiguous `mmap` arena. |
| `16..64` | `ID_HASH_MASK` | 48-bit identity hash, `ObjectId`, or lock/monitor payload. |

### Type Descriptors

- **`TypeTable`** (per collector): Lock-free dynamically paged table (256-slot pages, expanding past 65,536 types) read with `Acquire` loads. Primitive arrays reserve fixed IDs `1..=8` (`[Z`, `[B`, `[C`, `[S`, `[I`, `[J`, `[F`, `[D`); dynamic classes start at `FIRST_DYNAMIC_TYPE_ID = 9`. Each registered `TypeDescriptor` (`FlatObjectKind`, `instance_size`, `ref_offsets: Box<[u32]>`, optional `ReferenceKind` and `referent_offset`, opaque `klass_token`) is wrapped internally in a `CompiledTypeEntry` that precomputes:
  - `ref_word_bitmap: u64`: inline bitmask where bit `k` is set iff byte offset `HEADER_SIZE + k * size_of::<HeapRef>()` holds a traceable strong reference (excluding `Reference.referent`), covering up to 64 pointer-sized slots (512 B on 64-bit, 256 B on 32-bit `wasm32`) with zero indirect `ref_offsets` pointer chases during marking.
  - `has_overflow_refs: bool`: set only if any reference field lies outside the inline 64-word bitmap (falls back to `&desc.ref_offsets`).
  - `is_leaf: bool`: `ref_word_bitmap == 0 && !has_overflow_refs`, enabling the Green Tea leaf fast path, O(1) pure-leaf old-block dirty-card skip, and conservative leaf pretenuring.
  - `pretenure_allocs` / `pretenure_promotions` / `should_pretenure`: per-type atomic counters that promote leaf types with `>= 75%` survival after `>= 64` observations directly into `old_tlab` (`GEN_OLD` Immix blocks) or `GEN_OLD` Arena LOS so long-lived leaf data bypasses Young GC churn.
- **`GlobalRustTypes`** (process-global `OnceLock`, 64 pages × 256 slots): Keyed by `(std::any::TypeId, has_finalizer)`, storing payload layout, `needs_drop`, `may_contain_refs`, and function pointers for `trace_fn`, `trace_step_fn`, `drop_fn`, `finalize_fn`, `heap_owner_fn`, and `external_size_fn`.

---

## Immix Arena, Blocks, Bitmaps & Large Object Space

### 64 KiB Block Geometry

| Parameter | Value | Notes |
|---|---|---|
| `BLOCK_SIZE` | 65,536 B (64 KiB) | 64 KiB aligned (`BLOCK_MASK = 0xFFFF`); block header found in 1 bitmask (`addr & !0xFFFF`). |
| `LINE_SIZE` | 256 B | 256 lines per block (`LINES_PER_BLOCK = 256`). |
| `BLOCK_HEADER_SIZE` | 2,048 B | Occupies lines `0..8` (cards `0..4`); `USABLE_BLOCK_BYTES = 63,488` (96.88% payload utilization). |
| `CARD_SIZE` | 512 B | 128 cards per block (`CARD_DIRTY = 0`, `CARD_CLEAN = 1`). |
| `MARK_PAGE_SIZE` | 8,192 B (8 KiB) | 8 Green Tea marking pages per block (`512` granules = 64 B = exactly 1 cache line in `mark_bitmap` and `scanned_bitmap`). |
| `MAX_IMMIX_OBJECT_SIZE` | 16,384 B (16 KiB) | Objects `> 16 KiB` or with alignment `> 16 B` allocate in LOS. |
| `RECYCLE_LINE_LIMIT` | 232 lines | Young/mixed blocks with `<= 232` live lines (of 248 usable) are eligible for line-hole recycling. |
| `OLD_RECYCLE_LINE_LIMIT` | 200 lines | Sparse post-Full-GC old blocks (`<= 200` live lines) transition to `GEN_MIXED`; `201..=232` populate `old_recyclable_blocks`. |

```
64 KiB Immix Block (aligned to 0x10000):
+------------------------------------+------------------------------------------+
| BlockHeader (Lines 0..8 = 2,048 B) | Payload Lines 8..256 (63,488 B usable)   |
|  - state, generation (Y/O/MIXED)   |  - 8 x 8 KiB Green Tea marking pages     |
|  - page_queued (AtomicU8, 8 pages) |  - 16 B granule-aligned objects          |
|  - 64-bit cycle/tams/los IDs       |  - bump allocated into contiguous holes  |
|  - old_live_objects / charged      |  - GEN_MIXED segregates old vs young     |
|  - prev/curr/old_line_bitmap (96B) |    strictly at 256 B line granularity    |
|  - cards [128 x u8] (Wasm/Win)     |                                          |
|  - obj_start_bitmap [64 x u64]     |  (all 3 granule bitmaps 64 B cache-line  |
|  - mark_bitmap      [64 x u64]     |   aligned: 1 cache line per 8 KiB page)  |
|  - scanned_bitmap   [64 x u64]     |                                          |
|  - drop_list: AtomicPtr<DropList>  |                                          |
+------------------------------------+------------------------------------------+
```

### Key Per-Block Bitmaps

1. **Triple line bitmaps (`prev_line_bitmap`, `curr_line_bitmap`, `old_line_bitmap`, 32 B each)**:
   - `prev_line_bitmap` is read exclusively by TLABs scanning for free line holes; bits `0..8` are permanently set to protect the block header.
   - `curr_line_bitmap` is populated atomically during marking. At sweep time, `publish_swept_lines()` (or `publish_swept_lines_with_old()` for `GEN_MIXED`) publishes `curr_line_bitmap | old_line_bitmap | HEADER_LINES_MASK` into `prev_line_bitmap`, eliminating races with concurrent TLAB hole scanning.
   - `old_line_bitmap` pins surviving old-generation lines in `GEN_MIXED` blocks across Young collections. A 16-entry nibble LUT (`expand_old_line_granule_mask`) expands all 256 line bits into a 4,096-bit granule preservation mask in O(1) so Young sweep clears dead young objects while leaving old objects completely untouched.
2. **Cache-line-aligned Green Tea bitmaps (`mark_bitmap` = `seen`, `scanned_bitmap` = `scanned`, 512 B each)**:
   - Both bitmaps are `#[repr(C, align(64))]`, aligning each 8 KiB marking page (`8 × u64 = 512` granules) to a single 64-byte CPU cache line.
   - `mark_bitmap` is cleared on sweepable blocks at cycle start and set atomically via `SeqCst` `fetch_or` (`try_mark_granule`) during marking. Leaf objects immediately set their `scanned_bitmap` bit inline and never enqueue their page.
   - `page_queued: AtomicU8` tracks queued 8 KiB pages (`clear_page_queued` with `SeqCst` before reading `mark_bitmap` forms a Dekker pair with `try_mark_granule` + `try_enqueue_page`, guaranteeing zero missed objects).
3. **`obj_start_bitmap` (512 B = 4,096 bits, 1 bit per 16 B granule, 64 B aligned)**:
   - Set on every allocation. Enables O(1) dirty-card object discovery (`visit_objects_in_card` inspects the 32 granules covering a 512 B card plus a bounded backward scan for a spanning prior object) and O(1) interior-pointer validation.
4. **Lazy `DropList`**:
   - Heap-allocated only when a block receives an object with `HAS_DROP_BIT` or `HANDLE_REGISTERED_BIT`. Blocks holding pure flat Java objects never allocate a `DropList`. In `GEN_MIXED` blocks, Young sweep preserves all `is_old()` drop entries untouched.

### Platform Memory Backends & Large Object Space (LOS)

- **64-bit Unix (non-Miri)**: Reserves a single 64 KiB-aligned contiguous virtual address region via `mmap(MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE)` (sized to `clamp(2 * max_heap_bytes + 4 MiB, 8 MiB, 8 GiB)` or `2 GiB` when unbounded) paired with a flat dense `card_table` (`card_table_bias = card_table_ptr - (arena_base >> 9)`). Free single blocks sit in hot LIFO stacks; multi-block spans coalesce in a `BTreeMap<usize, usize>`. On Full GC, excess empty blocks release physical pages via `madvise(MADV_DONTNEED)` past the 4 KiB header page.
  - **Arena LOS**: Large objects (`> 16 KiB`, `align <= 16`) allocate `span_blocks = (BLOCK_HEADER_SIZE + aligned_size).div_ceil(BLOCK_SIZE)` contiguous blocks directly from the arena (`BLOCK_STATE_LARGE` + `BLOCK_STATE_LARGE_CONT`), with zero OS syscalls in steady state.
- **32-bit targets, non-Unix platforms & Miri**: Allocates 64 KiB-aligned slabs via `std::alloc::alloc_zeroed` with strict-provenance address masking and uses the inline `BlockHeader::cards` array.
- **External LOS**: Fallback via `std::alloc::alloc_zeroed` (`EXTERNAL_LOS_BIT`) for large objects on slab targets, over-aligned Rust types (`align > 16`), or contiguous VA exhaustion.

---

## Thread-Local Allocation Buffers (TLABs) & Root Structures

### `#[repr(C)] Tlab`

Each registered `ExecutionContext` owns a `Tlab` holding `(cursor, limit, block, alloc_mark_word, card_table_bias, satb_active_ptr, safepoint_flag_ptr, shadow_frame_top)` plus local statistics:

1. **Fast bump-pointer path**: Verifies `aligned_size <= limit - cursor`, advances `cursor`, zeroes the payload, writes the 16-byte `ObjectHeader`, and sets the granule bit in `obj_start_bitmap`.
2. **Hole & block refill**: When the current hole is exhausted, the TLAB scans `prev_line_bitmap` for the next contiguous free-line hole in the same recyclable block; if none remains, it retires the block (`BLOCK_STATE_FULL`), checks adaptive pacing and smooth proportional mutator assist (`prepare_tlab_refill`), and acquires either a recycled block (`GEN_YOUNG` or sparse `GEN_MIXED`) from `arena.recyclable_blocks` or a fresh 63,488-byte empty block.

### Precise Root Discovery

- **`ShadowFrame` (`#[repr(C)]`)**: Native-stack intrusive linked list (`prev`, `count`, `slots: *mut HeapRef`) used for spilled compiled-frame references.
- **`HandleStorage` / `HandleScope`**: Per-mutator lock-free bump allocator of up to 64 lazily allocated `HandleChunk`s × 512 atomic slots (32,768 scoped handles/thread) with O(1) push and O(1) scope rewind on drop.
- **`FrameRootScanner`**: Thread-registered callback allowing the interpreter stack to expose live frame roots directly during a handshake without maintaining per-slot reference counts.
- **`GlobalRoots`**: 16-way sharded registry (`GLOBAL_SHARDS = 16`, thread-local round-robin shard hint) storing long-lived VM roots, statics, and Rust `GcRootGuard` / `Gc` handles (`GlobalRootSlot` encodes `((index + 1) << 4) | shard`).

---

## Zero-STW Asynchronous Handshake Protocol

`HandshakeCoordinator` manages a list of `MutatorSlot`s. Each slot's atomic `state` tracks whether the mutator is:

- `MUTATOR_DETACHED (0)`: Outside managed execution (idle, blocked on I/O, suspended across `.await`, or running a native slow path inside `detach_while`).
- `1..u32::MAX - 1`: Actively attached (nesting depth). Nested distinct `ExecutionContext`s on the same OS thread automatically suspend the outer slot via an `AttachToken` so at most one slot is attached per OS thread.
- `MUTATOR_SCANNING (u32::MAX)`: Temporarily claimed by the collector to scan the detached slot's roots and SATB buffer.

```mermaid
sequenceDiagram
    participant GC as GC Coordinator
    participant D as Detached Mutator
    participant A as Attached Mutator

    GC->>GC: Increment global handshake epoch
    GC->>D: Set safepoint_flag = 1
    GC->>A: Set safepoint_flag = 1
    Note over GC,D: Detached mutator needs no wakeup
    GC->>D: CAS state DETACHED -> SCANNING
    GC->>D: Scan ShadowFrames, FrameRootScanner, HandleStorage, SATB buffer
    GC->>D: Store state = DETACHED, ack_epoch = epoch
    Note over A: Attached mutator reaches next poll
    A->>A: Observe safepoint_flag != 0 -> acknowledge_self_with_epoch()
    A->>GC: Scan own roots + drain SATB, store ack_epoch, Dekker-recheck epoch
    GC->>GC: All slots acked -> proceed to next GC phase
```

`acknowledge_self_with_epoch` uses a `SeqCst` Dekker epoch recheck before returning so a back-to-back handshake raising `safepoint_flag = 1` concurrently with a mutator's acknowledgement can never suffer a lost-wakeup flag clobber. On single-threaded WebAssembly, `execute_handshake` scans all cooperative slots directly without spin-waiting.

---

## Collection Cycle, Write Barriers & Reference Processing

### Cycle State Machine (`CycleStage`)

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Preparing: Pacing trigger / explicit collect / OOM recovery
    Preparing --> RootScan: Parallel/bounded 32-block bitmap clear + SATB open
    RootScan --> Marking: Handshake #1 + GlobalRoots + Lane 2 card/allocating scans
    Marking --> Remark: Mark queue empty
    Remark --> RefProcess: Handshake #2 + SATB drain + Lane 2 dirty cards + closure
    RefProcess --> Sweeping: 5-step Java Reference Processor + satb_active = 0
    Sweeping --> Finishing: All sweepable blocks processed
    Finishing --> Idle: Reclaim empty blocks & LOS, update stats/IHOP/tenuring, schedule follow-up
```

1. **`Idle -> Preparing`**: Retires fallback, old-pretenuring, and detached TLABs, increments 64-bit `active_cycle_id`, drains recyclable pools, and snapshots non-`ALLOCATING` blocks into `prep_blocks`. For small heaps (`<= 32` blocks), `Preparing` runs inline; for larger heaps, workers claim 32-block slices in parallel (and Wasm `step()` advances 1 bounded 32-block slice per call) to clear per-block `mark_bitmap`, `scanned_bitmap`, `page_queued`, and `curr_line_bitmap` on sweepable blocks before activating the SATB barrier (`satb_active = 1`) and transitioning to `RootScan`.
2. **`RootScan`**: For Young cycles, snapshots and clears dirty `GEN_OLD` and `GEN_MIXED` cards *before* handshake round 1 (skipping pure-leaf old blocks where `has_ref_objects == false` in O(1)). Executes handshake round 1, publishes post-`RootScan` `tams_cycle_id`, scans all 16 `GlobalRoots` shards, and enqueues the pre-handshake dirty-card snapshots (`DirtyImmixCard`, `DirtyLosCard`, `DirtyExtLos`) plus 8-word slices of pre-TAMS allocating blocks (`AllocatingBlock`) onto Lane 2 so all GC workers scan them in parallel (and Wasm `step()` processes them in bounded increments).
3. **`Marking`**: Parallel Green Tea 8 KiB page-oriented marking across per-worker lock-free FIFO rings (`PageFifoRing`, Lane 1) and the object/chunk queue (Lane 2 for LOS, large `ReferenceArray` slices `> 512` elements with immediate half-splitting when `local_chunks.len() > 16`, dirty-card chunks, allocating-block root slices, TAMS newborn parents, and resumable Rust `Gc<T>`). Each popped 8 KiB page computes `seen & !scanned` via SIMD and scans objects in strictly ascending address order using inline 64-word `CompiledTypeEntry::ref_word_bitmap` and SIMD `ReferenceArray` non-null filtering.
4. **`Remark`**: Snapshots and clears newly dirtied `GEN_OLD`/`GEN_MIXED` cards (skipping pure-leaf old blocks) before handshake round 2, executes handshake round 2 to drain remaining thread-local SATB buffers and stack roots, re-scans `GlobalRoots`, enqueues the dirty-card snapshot onto Lane 2, and drains transitive closure across both lanes.
5. **`RefProcess` (5-Step Java Reference Processor)**: Processes both Rust `GcWeak` / `FlatWeak` slots and flat `java.lang.ref.Reference` objects while releasing `reference_lock` before transitive mark drains to prevent lock-order inversion with `cell::RwLock`:
   - **Step 1**: Clear unreachable `Soft` and `Weak` referents; record tentative owner enqueues.
   - **Step 2**: Discover unreachable `Final` referents, mark them alive (resurrection closure), and record tentative owner enqueues.
   - **Step 3**: Enqueue reachable `Soft` / `Weak` / `Final` owners onto `pending_refs` (strongly rooted via `GlobalRootSlot`).
   - **Step 4**: Process `Phantom` (clear referent) and Java 8 `PhantomRetained` (retain referent + closure) and enqueue reachable owners.
   - **Step 5**: Prune dead reference entries, wake `pending_wakers`, atomically close `active_mark_barriers` while verifying all worker rings and Lane 2 are empty (`satb_active = 0`), run optional post-mark `verify_heap`, and enter `Sweeping`.
6. **`Sweeping` & `Finishing`**: Parallel 32-block sweep destroys dead `DropList` entries (preserving old entries in `GEN_MIXED` during Young GC), updates exact O(1) live counts, runs SIMD `starts & (marks | old_mask)` bitmap cleanup, promotes aged survivors using the dynamic tenuring threshold (dirtying full object card ranges for pointer-bearing objects and updating per-type leaf pretenuring stats), transitions sparse old blocks (`<= 200` live lines) to `GEN_MIXED` (or `201..=232` to `old_recyclable_blocks`), publishes swept line bitmaps, reclaims empty blocks and LOS spans, runs optional post-sweep `verify_heap`, records `CycleSummary` & phase latency histograms, updates `PacingController` (dynamic tenuring, IHOP old-gen occupancy threshold, DATAS soft heap target, and `active_worker_target`), and trims excess idle RSS via `madvise(MADV_DONTNEED)` when the live set shrinks.

### Write Barriers & JIT Elision (`ristretto_jit`)

- **Card-table write barrier (generational)**: Stores of non-null references into heap objects write `CARD_DIRTY (0)` to the 512 B card covering the slot address (`card_table[(addr - arena_base) >> 9]` on Unix, `BlockHeader::cards` on Wasm/Windows/Miri, or `ExternalLosEntry::dirty_card`). Because Young GC clears dirty cards *before* the RootScan/Remark handshakes and scans them *after*, mutator write barriers use a plain 1-byte relaxed store with zero `StoreLoad` fences (`mfence`).
- **SATB pre-write barrier (concurrent marking)**: Guarded by a 1-byte load of `satb_active`. When active, the overwritten reference is recorded into the mutator's 256-entry thread-local `satb_buffer` (flushing lock-free into Green Tea page bitmaps and worklists when full), guaranteeing snapshot completeness without stopping mutators.
- **V8-style JIT barrier & fence elision (`ristretto_jit/src/fast/compiler.rs`)**: Per-basic-block `BarrierElisionState` (reset at CFG merges and safepoints, propagated into inlined constructors via `seed_for_inline`) elides:
  - Card marks and first-write SATB barriers on freshly allocated young `new` instances (`fresh_young`, invalidated on escape, call, or safepoint; `anewarray` intentionally preserves card marks so selective LOS re-zeroing remains exact).
  - Card marks when storing known `null` (`aconst_null`), duplicate card marks to the same `(owner, exact_offset)` within a basic block, and redundant null checks on proven non-null receivers.
  - On x86-64 TSO, inline TLAB `obj_start_bitmap` publishing uses a single-writer aligned plain `load + or + store` instead of `LOCK OR` because every allocating TLAB block is exclusively owned (`state == ALLOCATING`, `sweep_cycle_id == 0`) and TSO preserves Store-Store order.

### Adaptive GC Pacing, Generational Heuristics & DATAS Sizing (`pacing.rs`)

- **ZGC/Go adaptive pacing**: `PacingController` samples allocation rate (`alloc_rate_bps` + variance) every 256 KiB and tracks separate Young/Full cycle durations (+ variance) and survival rates (`survival_ppm`). Proactive triggers start concurrent GC when remaining headroom approaches `alloc_rate * (cycle_mean + 2*sigma) + safety_reserve`, publishing lock-free cached thresholds (`pacing_debt_trigger`, `pacing_occupancy_trigger`, `pacing_soft_heap_target`) for zero-contention hot-path checks. Bare clockless `wasm32` falls back to deterministic allocation-per-step ratios without fabricating timing metrics.
- **G1-style adaptive IHOP, dynamic tenuring & leaf pretenuring**:
  - **Dynamic tenuring (`2..=6`)**: Adapts the Young-to-Old promotion age from recent Young survival rates (lowering to `2` when survival is high to avoid repeatedly copying long-lived survivors, raising up to `6` when survival is low to keep short-lived garbage out of `GEN_OLD`).
  - **Adaptive IHOP**: Tracks old-generation promotion rate and Full GC duration to trigger concurrent Full GCs when `old_bytes` approaches `old_target - promo_rate * full_duration - reserve`, replacing fixed `full_gc_interval` modulo cadence once telemetry warms up (while honoring explicit user-configured `full_gc_interval`).
  - **Conservative leaf pretenuring**: Leaf-only types (`is_leaf == true`) whose survival/promotion ratio reaches `>= 75%` after `>= 64` observations allocate directly into `old_tlab` (acquiring from `old_recyclable_blocks` or fresh `GEN_OLD` blocks) or `GEN_OLD` Arena LOS, bypassing Young GC completely without adding dirty-card roots.
- **Smooth Go-style proportional mutator assist**: While a concurrent cycle is active and projected allocation enters the upper half of the pacing zone, mutators not holding managed `cell::RwLock` guards (`!cell::has_guards()`) ramp smoothly from `0` to `4` bounded assist steps per TLAB refill. At 100% hard `max_heap_bytes`, `make_room` runs Young -> Full -> Full recovery before returning `Error::OutOfMemory`.
- **.NET DATAS dynamic heap & worker sizing**: Peak-decay EWMA live-set tracking and a GC-CPU feedback loop (`target_gc_cpu_percent`, default `8%`) steer `headroom_multiplier` (`0.35..=2.0`) and `soft_heap_target` (honoring optional ZGC-style `soft_max_heap_bytes` without causing OOM on transient spikes, and eliminating 8 MiB thrashing on large unbounded heaps). When the live set shrinks on Full GC, `Arena::trim_idle_blocks_to_target` releases excess free payload pages via `madvise(MADV_DONTNEED)`. With `threads(0)`, workers start at 1 and lazily scale `active_worker_target` across `1..=clamp(available_parallelism / 2, 1, 8)` at cycle boundaries, parking excess workers silently on `cycle_cv` when the heap shrinks.

### Correctness Verification & End-to-End Latency Telemetry

- **3-layer verification suite**: (1) Exhaustive weak-memory DFS protocol model checker (`tests/protocol_models.rs`, 7 models) covering Dekker handshakes, asymmetric pre-handshake card clearing, relaxed Store-Store card-mark reordering, SATB admission closure, and Green Tea `seen`/`scanned`/`page_queued` invariants; (2) opt-in runtime heap-invariant verifier (`ConfigurationBuilder::verify_heap(true)` and `GarbageCollector::verify_heap()`, validating bitmap containment, Green Tea scan completeness, `GEN_MIXED` line segregation, referential integrity, generational dirty-card invariants, and exact accounting); (3) multi-threaded adversarial stress tests (`tests/concurrent_verification.rs`, `tests/old_gen_reuse.rs`, `tests/generational_heuristics.rs`, `tests/incremental_tracing.rs`).
- **End-to-end latency histograms & JFR cycle summaries**: `LatencyHistogram` (100-bucket log-linear, zero heap allocation, sub-20 ns record) tracks p50/p95/p99/p99.9/p99.99/max across all 7 GC phases, Young/Full cycle totals, handshake rounds, per-mutator TTSP, TLAB refills, mutator assist, allocation stalls, and write-barrier slow paths. A 64-entry `CycleSummaryRing` exposes `recent_cycles()` and streaming `drain_completed_cycles()` (with `RISTRETTO_GC_TELEMETRY=1` JSON dump support in `ristretto_vm/examples/gc_compare.rs`).

### Execution Modes: Native vs. WebAssembly

| Aspect | Native (`unix` / `windows`) | WebAssembly (`wasm32-wasip3`, `wasm32`/`wasm64`) |
|---|---|---|
| Collector threads | 1..=8 background workers (`threads(0)` DATAS-scales `1..=clamp(cpus/2, 1, 8)`) | 0 background threads; cooperative `step()` at allocation/yield points |
| SIMD kernels | Runtime-dispatched x86-64 AVX-512/AVX2/SSE2; AArch64 NEON | Wasm `simd128` (when `-C target-feature=+simd128`), scalar fallback otherwise |
| Heap backing | Contiguous arena on 64-bit Unix, 64 KiB-aligned slabs elsewhere | 64 KiB-aligned slab pool (`alloc_zeroed`) |
| Card table | Flat table for contiguous arenas, inline cards for slabs | Inline 128 B `BlockHeader::cards` |
| Handshake | Asynchronous per-slot CAS + Dekker safepoint poll | Direct cooperative scan of all slots (zero spin-wait) |
| Clocks | `CLOCK_MONOTONIC` / `Instant` | Host clock (WASIp3) or deterministic work-budget clockless mode (bare `wasm32`) |

---

## Flat Packed JVM Objects, Arrays & Zero-Refcount Interpreter

JVM object instances, primitive arrays, and reference arrays allocate directly into Immix blocks and Arena/External LOS with zero per-object Rust heap wrappers (`RwLock`, `Vec`, or `Arc`).

### Class Field Packing & `TypeDescriptor` (`ristretto_classloader/src/class.rs`)

- **`InstanceLayout`**: Computed once per `Class`, starting after `HEADER_SIZE` (16 B) or the superclass's `raw_instance_end` (preserving superclass field offsets verbatim for polymorphic field loads). Within each class level, declared instance fields are packed by `FlatFieldKind` alignment order (`Reference` -> `Long`/`Double` -> `Int`/`Float` -> `Char`/`Short` -> `Boolean`/`Byte`), naturally aligned, and padded to a 16-byte granule multiple (`instance_size`).
- **Enum-free tracing**: `InstanceLayout` extracts `ref_offsets: Box<[u32]>` (plus `reference_kind` and `referent_byte_offset` for `java.lang.ref.Reference` subclasses) into the collector's `TypeDescriptor`. During marking, the collector walks `ref_offsets` directly without branching on field types or touching class metadata locks.
- **Per-class `type_id` cache**: Primitive arrays use fixed IDs `1..=8`. Reference arrays and instance classes cache `(cached_collector, cached_type_id)` atomically on `Class` for a 2-instruction lookup on the hot path.
- **Lock-free `StaticFieldStorage`**: Static fields mirror their raw 64-bit payload (`raw: AtomicU64`) alongside rooted `Value` storage so primitive `getstatic`/`putstatic` and reference `getstatic` read without locks.

### Flat Heap Handles & Zero-Lock Access (`ristretto_classloader/src/gc_object.rs`)

- **`GcObject`**: Rooted Rust handle (`header: *mut ObjectHeader`, `collector: Weak<GarbageCollector>`, `root_slot: GlobalRootSlot`) used in `Value::Object(Option<GcObject>)`, statics, and values held across `.await`.
- **Zero-lock views & direct JMM accessors**: `FlatObjectView`, `FlatObjectArray`, `FlatReference`, `FlatSliceRef`/`FlatSliceMut`, and `GcObjectWeak` (wrapping `FlatWeak`) access fields and array elements directly at header-relative offsets, enforcing JMM `volatile` ordering (`Acquire`/`SeqCst`), `Reference.referent` read/write barriers, and SATB + card-table write barriers on reference stores.

### Zero-Refcount Interpreter (`ristretto_vm/src/`)

- **`FrameValue`**: Unrooted 16-byte `Copy` enum (`Unused | Int | Long | Float | Double | Object(HeapRef)`) backing `LocalVariables` and `OperandStack`.
- **Unpinned synchronous execution**: While executing synchronously inside `JavaStack`, `LocalVariables` and `OperandStack` leave `pinned = None` and expose raw `HeapRef`s directly to the collector via `Thread`'s registered `FrameRootScanner`. Stack manipulation (`aload`, `astore`, `dup`, `pop`, `swap`), field/array operations (`flat_fast.rs`), and synchronous calls/returns perform **zero** atomic root-table operations; slots are pinned only when leasing frames outside `JavaStack` or crossing `.await` boundaries.
- **Per-class fast caches (`AllocRefCache`)**: Caches `(type_id, instance_size, extra_flags, class)` for synchronous `new`/`newarray`/`anewarray` and `CachedTypeCheck` entries for synchronous `checkcast`/`instanceof`.

---

## Flat-Heap Cranelift Fast-Path JIT Integration

`ristretto_jit::fast` and `ristretto_vm::fast_jit` compile hot Java methods directly against the flat Immix heap layout using Cranelift, eliminating interpreter dispatch and FFI round-trips on the allocation, barrier, and safepoint hot paths.

### Pinned Context & Inline Caches (`ristretto_jit/src/fast/abi.rs`)

- **`FastJitContext` (`#[repr(C)]`)**: Passed in register 0 to every compiled `FastFunction`. Holds live TLAB pointers (`tlab_cursor`, `tlab_limit`, `tlab_span_start`, `alloc_mark_word`, `local_alloc_objects`), collector barrier/safepoint addresses (`safepoint_flag`, `satb_active`, `card_table_bias`, `arena_base`, `arena_len`), `shadow_frame_top`, `pending_exception`, `vm_ctx`, `object_array_type_id`, and `call_depth` (bounded by `MAX_FAST_CALL_DEPTH = 512`).
- **`FastShadowFrame` (`#[repr(C)]`)**: Compile-time asserted byte-for-byte identical to `ristretto_gc::ShadowFrame`, linked on the native stack and populated only across GC-safe slow-path FFI calls and safepoint polls using liveness sets from `ReferenceLiveness`.
- **`FastIcTable`**: Per-function pinned inline caches (`AllocIc`, `FieldIc`, `StaticIc`, `TypeCheckIc`, `CallIc`) holding resolved offsets, `type_id`s, `StaticFieldStorage::raw` pointers, and monomorphic compiled callee pointers while retaining strong `Arc` ownership of backing metadata.
- **Register calling convention**: Up to `MAX_REG_ARGS = 4` Java arguments pass directly in CPU registers `(ctx, a0..a3) -> u64`; higher arities use `(ctx, args_ptr) -> u64`.

### Inline GC Lowering (`ristretto_jit/src/fast/compiler.rs`)

- **Inline TLAB bump allocation (`new`, `newarray`, `anewarray`)**: Loads `tlab_cursor`/`tlab_limit`, performs a single unsigned bounds check (`next <= limit`), advances `tlab_cursor`, writes the 16-byte `ObjectHeader`, publishes the `BlockHeader::obj_start_bitmap` bit via `atomic_rmw(Or)` (dynamically derived via `offset_of!`), and zeroes the payload inline.
- **Inline write barriers (`putfield`, `putstatic`, `aastore`)**:
  1. 1-byte load of `*satb_active`; only when non-zero does the cold branch load the overwritten reference, spill live references to `FastShadowFrame`, and invoke `jit_fast_satb_barrier`.
  2. Plain or `volatile` atomic store.
  3. Card mark `*(card_table_bias + (slot_addr >> 9)) = 0` when storing a non-null reference inside the contiguous arena.
- **Loop-backedge safepoint polls**: Every backward branch checks `*safepoint_flag` (1 byte) and branches cold to spill live references into `FastShadowFrame` and call `jit_fast_safepoint_poll`.
- **Bytecode inlining & intrinsics**: `InlineProvider` inlines small callees (`<= 260` instructions, up to `MAX_INLINE_DEPTH = 2`) and lowers hot intrinsics (`System.nanoTime`, `Long/Integer.numberOfLeadingZeros`, `Math.min/max`, no-op `Object.<init>`) directly into Cranelift IR.
- **GC-safe async FFI slow paths (`ristretto_vm/src/fast_jit.rs`)**: Slow paths (`run_async_gc_safe`) flush the JIT TLAB and `ShadowFrame` (`jit_tlab_sync_out`), detach the `ExecutionContext` (`gc_ctx.detach_while`) before running `block_in_place` / `block_on` for async VM operations (class loading, monitors, OOM recovery), and re-sync the TLAB on return (`jit_tlab_sync_in`) so blocking slow paths never delay zero-STW GC handshakes.

---

## Green Tea Page Marking, Dual-Lane Work Stealing, SIMD Scanning, `GEN_MIXED` & G1-TAMS

### Green Tea 8 KiB Page Marking & Dual-Lane Work Stealing (`collector/{marking,worklist}.rs`)

- **Cache-aware 8 KiB page coalescing**: Marking separates object discovery (`mark_bitmap` / `seen`) from scanning (`scanned_bitmap` / `scanned`) across 8 KiB sub-block pages (8 pages/block, 1 cache line per bitmap per page). Discovered leaf objects mark `scanned_bitmap` inline and never enqueue a page; non-leaf Immix objects atomically claim `page_queued` (`0 -> 1`) so sibling hits on the same 8 KiB page coalesce into a single 8-byte strict-provenance `PageRef` push.
- **Dual-lane per-worker work stealing**: Lane 1 uses per-worker 256-entry lock-free FIFO rings (`PageFifoRing`) so pages stay queued long enough to accumulate sibling hits before scanning in ascending address order; idle workers steal the oldest half from peer rings while preserving `min_leave = 1` on actively scanning peers to protect coalescing. Lane 2 handles LOS objects, sliced `ReferenceArray` chunks (`> 512` elements), TAMS newborn parents, and resumable/busy Rust `Gc<T>` objects.
- **SIMD-assisted scanning & sweeping (`simd.rs`)**: Runtime-dispatched x86-64 (`AVX-512F+BW+VL -> AVX2 -> SSE2`), AArch64 `NEON`, and Wasm `simd128` accelerate (1) 8 KiB `seen & !scanned` diffs, (2) 64-word `obj_start_bitmap` sweep cleanup `starts & (marks | preserve)`, (3) bulk 512 B dirty-card scans, and (4) `ReferenceArray` non-null filtering paired with inline 64-word `CompiledTypeEntry::ref_word_bitmap` instance scanning.
- **Line-segregated `GEN_MIXED` old-generation reuse (`collector/sweep.rs`)**: Sparse post-Full-GC old blocks (`<= 200` live lines) snapshot surviving lines into `old_line_bitmap` and return free lines to normal TLABs (`GEN_MIXED`). Young sweep preserves old lines in O(1) via a 16-entry nibble LUT mask (`expand_old_line_granule_mask`) while recycling dead young holes; moderately sparse old blocks (`201..=232` lines) populate `old_recyclable_blocks` (`acquire_old_recyclable_block`) as the hook for future pretenuring.

### Post-`RootScan` G1-TAMS & Lock-Free SATB Pre-Filtering

- Immediately after the `RootScan` handshake completes, the collector publishes `tams_cycle_id = cycle_id` (`Release`). Every Immix block, Arena LOS span, and External LOS entry acquired thereafter is stamped with `tams_cycle_id` and treated as implicitly black for the remainder of the cycle; newborn parents allocated with pre-populated children during marking (`allocate_rust_raw`, `alloc_flat_clone_rooted_async`) enqueue child tracing explicitly under `begin_mark_barrier()`.
- `mark_header_one` and `satb_record_slow` filter out `tams_cycle_id >= cycle_id`, already-marked granules/LOS spans, and `GEN_OLD` objects during Young cycles completely lock-free before touching `satb_buffer` or worklists. Full `satb_buffer` flushes drain into a stack-allocated `[MarkPtr; 256]` array with zero heap allocation.

### Selective LOS Re-Zeroing & Fast JIT Optimizations (`arena/los.rs`, `tlab.rs`)

- **Lock-free JIT LOS fast path**: `ExecutionContext::jit_try_alloc_los_flat` bypasses the `slot.tlab` mutex and TLAB sync when heap headroom exists and `safepoint_flag == 0`.
- **L3-hot concurrent pre-zeroing & selective card-tracked re-zeroing**: Reclaimed 1-block Arena LOS spans are pre-zeroed outside the `arena.contiguous` lock in 32-block L3-hot chunks and pushed to `free_singles_zeroed`. Dead `GEN_YOUNG` 1-block `ReferenceArray` spans that began fully zeroed with clean cards (`DIRTY_WAS_FULLY_ZEROED`) re-zero only the 16-byte `ObjectHeader` plus dirty 512 B payload cards (via `simd::visit_dirty_cards`) — sound because every non-null reference store dirties its card and young-generation cards are never cleared before reclamation.

### Fast JIT Compile-Time Constant Folding & Branchless Card Marks

- `VmInlineProvider` (`ristretto_vm/src/jit.rs`) resolves instance field offsets/volatility (`ResolvedInstanceField`), initialized static field `StaticFieldStorage::raw` pointers (`ResolvedStaticField`), and constant instance allocation sizes at compile time, eliminating `FieldIc`/`StaticIc` loads and branches while preserving JVMS `final`-field write checks.
- Small constant payloads (`<= 64 B`) unroll inline zeroing into straight-line 8-byte stores, and `obj_start_bitmap` bit indexing lowers to compact shifts.
- On Unix contiguous arenas (`FlatHeapAbi::arena_always_contiguous`), reference stores into final in-arena classes emit a 2-instruction unconditional branchless card mark (`ushr_imm 9; iadd card_table_bias; store 0`).

---

## Performance Benchmarks

See [benchmarks/gc/PERFORMANCE.md](../benchmarks/gc/PERFORMANCE.md) for measured saturation throughput, scheduled-arrival tail latency (p99.9 / p99.99), peak RSS, zero-STW pause audits, and SVG comparison graphs against all six OpenJDK 25 GC implementations (`Serial`, `Parallel`, `G1`, `ZGC`, `Shenandoah`, `Generational Shenandoah`) as well as `wasm32-wasip3` / Wasmtime cooperative GC measurements.
