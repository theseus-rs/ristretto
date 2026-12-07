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
        BLK["64 KiB Immix Blocks<br/>(256 B lines, mark_bitmap,<br/>obj_start_bitmap, DropList)"]
        CT["512 B Card Table<br/>(flat dense on Unix;<br/>inline on Wasm/Win/Miri)"]
        LOS["Large Object Space (LOS)<br/>(Arena coalescing spans +<br/>External LOS fallback)"]
    end

    subgraph Collector["GarbageCollector State Machine"]
        CYC["Idle -> RootScan -> Marking -> Remark -> RefProcess -> Sweeping -> Finishing"]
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
    CYC --> BLK
    CYC --> LOS
    CYC --> RP
    BLK --> TT
    WRK --> CYC
```

### Source Module Inventory (`ristretto_gc/src/`)

| Module | Responsibility |
|---|---|
| `header.rs` | 16-byte `ObjectHeader`, `HeapRef`, `FlatObjectKind`, lock-free paged `TypeTable`, and process-global `GlobalRustTypes` / `RustTypeDescriptor`. |
| `arena.rs` | 64 KiB Immix `BlockHeader`, double-buffered 256 B line bitmaps, 512 B card table, `obj_start_bitmap`, `mark_bitmap`, lazy `DropList`, coalescing Arena LOS, External LOS, and Native `mmap` / Wasm slab backends. |
| `tlab.rs` | `#[repr(C)] Tlab` bump-pointer allocator, `ExecutionContext` lifecycle (`with`, `scope`, `detach_while`), and JIT/interpreter TLAB sync and slow-path allocation bridges. |
| `handshake.rs` | Zero-STW `HandshakeCoordinator`, `MutatorSlot` state machine (`DETACHED` / `ATTACHED` / `SCANNING`), nested `AttachToken`, `FrameRootScanner`, and per-mutator SATB buffers. |
| `handles.rs` | `ShadowFrame` (`#[repr(C)]`), lock-free bump-allocated `HandleStorage` / `HandleScope` / `ScopedHandle`, and 16-way sharded `GlobalRoots` (`GlobalRootSlot`). |
| `collector.rs` | `GarbageCollector`, `CycleStage` state machine, marking, sweeping, 5-step Java reference processor, SATB + card-table write barriers, pacing/assist, and OOM recovery. |
| `gc.rs`, `root_guard.rs` | Rust `Gc<T>` smart pointer (`Owner::Root` via `triomphe::Arc` vs `Owner::Edge` with SATB deletion barrier) and RAII `GcRootGuard<T>`. |
| `cell.rs` | Managed `cell::RwLock<T>` guards with thread-local `GUARD_DEPTH` tracking and automatic mutation barrier publication on write-guard drop. |
| `weak.rs`, `finalizer.rs` | `ReferenceKind` (`Soft`, `Weak`, `Final`, `Phantom`, `PhantomRetained`), `GcWeak<T>`, `FlatWeak`, and `Finalize` trait. |
| `config.rs`, `diagnostics.rs`, `clock.rs`, `pause_recorder.rs` | `Configuration` / `ConfigurationBuilder`, `Statistics`, allocation-free `Diagnostics`, monotonic clock abstraction, and feature-gated cross-platform `PauseRecorder`. |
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

- **`TypeTable`** (per collector): Lock-free two-level paged array (256 pages × 256 `AtomicPtr<TypeDescriptor>` = up to 65,536 types) read with two `Acquire` loads. Primitive arrays reserve fixed IDs `1..=8` (`[Z`, `[B`, `[C`, `[S`, `[I`, `[J`, `[F`, `[D`); dynamic classes start at `FIRST_DYNAMIC_TYPE_ID = 9`. Each `TypeDescriptor` stores `FlatObjectKind` (`Instance`, `PrimitiveArray { element_size }`, `ReferenceArray`), `instance_size`, `ref_offsets: Box<[u32]>`, optional `ReferenceKind` and `referent_offset`, and an opaque `klass_token`.
- **`GlobalRustTypes`** (process-global `OnceLock`, 64 pages × 256 slots): Keyed by `(std::any::TypeId, has_finalizer)`, storing payload layout, `needs_drop`, `may_contain_refs`, and function pointers for `trace_fn`, `drop_fn`, `finalize_fn`, `heap_owner_fn`, and `external_size_fn`.

---

## Immix Arena, Blocks, Bitmaps & Large Object Space

### 64 KiB Block Geometry

| Parameter | Value | Notes |
|---|---|---|
| `BLOCK_SIZE` | 65,536 B (64 KiB) | 64 KiB aligned (`BLOCK_MASK = 0xFFFF`); block header found in 1 bitmask (`addr & !0xFFFF`). |
| `LINE_SIZE` | 256 B | 256 lines per block (`LINES_PER_BLOCK = 256`). |
| `BLOCK_HEADER_SIZE` | 1,536 B | Occupies lines `0..6` (cards `0..3`); `USABLE_BLOCK_BYTES = 64,000` (97.66% payload utilization). |
| `CARD_SIZE` | 512 B | 128 cards per block (`CARD_DIRTY = 0`, `CARD_CLEAN = 1`). |
| `MAX_IMMIX_OBJECT_SIZE` | 16,384 B (16 KiB) | Objects `> 16 KiB` or with alignment `> 16 B` allocate in LOS. |
| `RECYCLE_LINE_LIMIT` | 234 lines | Blocks with `<= 234` live lines (of 250 usable) are eligible for line-hole recycling. |

```
64 KiB Immix Block (aligned to 0x10000):
+------------------------------------+------------------------------------------+
| BlockHeader (Lines 0..6 = 1,536 B) | Payload Lines 6..256 (64,000 B usable)   |
|  - state, generation, age, stats   |  - 16 B granule-aligned objects          |
|  - prev_line_bitmap [4 x u64]      |  - bump allocated into contiguous holes  |
|  - curr_line_bitmap [4 x u64]      |  - zero relocation required              |
|  - old_line_bitmap  [4 x u64]      |  - sparse GEN_OLD holes recycled in-place|
|  - cards [128 x u8] (Wasm/Win)     |                                          |
|  - obj_start_bitmap [64 x u64]     |                                          |
|  - mark_bitmap      [64 x u64]     |                                          |
|  - drop_list: AtomicPtr<DropList>  |                                          |
+------------------------------------+------------------------------------------+
```

### Key Per-Block Bitmaps

1. **Triple line bitmaps (`prev_line_bitmap`, `curr_line_bitmap`, `old_line_bitmap`, 32 B each)**:
   - `prev_line_bitmap` is read exclusively by TLABs scanning for free line holes; bits `0..6` are permanently set to protect the block header.
   - `curr_line_bitmap` is populated atomically during marking. At sweep time, `publish_swept_lines()` copies `curr_line_bitmap` (or `old_line_bitmap | curr_line_bitmap` for mixed old blocks) into `prev_line_bitmap`, eliminating any race between concurrent TLAB hole scanning and concurrent marking.
   - `old_line_bitmap` tracks lines occupied by promoted `GEN_OLD` objects so sparse `GEN_OLD` blocks (`live_lines <= RECYCLE_LINE_LIMIT`) can be recycled in place for new young allocations (`has_young_allocs = true`) without moving objects, partitioning `obj_start_bitmap` words into exact old vs. young granule masks during minor sweeps.
2. **`mark_bitmap` (512 B = 4,096 bits, 1 bit per 16 B granule)**:
   - Cleared on sweepable blocks at cycle start and set atomically via `fetch_or` (`try_mark_granule`) during marking. Because marks live outside `ObjectHeader`, concurrent marking never dirties object cache lines and 2-bit color wraparound bugs are structurally impossible.
3. **`obj_start_bitmap` (512 B = 4,096 bits, 1 bit per 16 B granule)**:
   - Set on every allocation. Enables O(1) dirty-card object discovery (`visit_objects_in_card` inspects the 32 granules covering a 512 B card plus a bounded backward scan for a spanning prior object) and O(1) interior-pointer validation.
4. **Lazy `DropList`**:
   - Heap-allocated only when a block receives an object with `HAS_DROP_BIT` or `HANDLE_REGISTERED_BIT`. Blocks holding pure flat Java objects never allocate a `DropList`.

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
2. **Hole & block refill**: When the current hole is exhausted, the TLAB scans `prev_line_bitmap` for the next contiguous free-line hole in the same recyclable block; if none remains, it retires the block (`BLOCK_STATE_FULL`), checks pacing/assist thresholds (`prepare_tlab_refill`), and acquires either a recycled young/mixed block from `arena.recyclable_blocks`, a sparse old block from `arena.recyclable_old_blocks`, or a fresh 64,000-byte empty block.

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
    A->>A: Observe safepoint_flag != 0 -> acknowledge_self()
    A->>GC: Scan own roots + drain SATB buffer, store ack_epoch = epoch
    GC->>GC: All slots acked -> proceed to next GC phase
```

On single-threaded WebAssembly, `execute_handshake` scans all cooperative slots directly without spin-waiting.

---

## Collection Cycle, Write Barriers & Reference Processing

### Cycle State Machine (`CycleStage`)

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> RootScan: Pacing trigger / explicit collect / OOM recovery
    RootScan --> Marking: Handshake #1 + GlobalRoots + Young dirty-card scan
    Marking --> Remark: Mark queue empty
    Remark --> RefProcess: Handshake #2 + SATB drain + transitive closure
    RefProcess --> Sweeping: 5-step Java Reference Processor + satb_active = 0
    Sweeping --> Finishing: All sweepable blocks processed
    Finishing --> Idle: Reclaim empty blocks & LOS, update stats, schedule follow-up if needed
```

1. **`Idle -> RootScan`**: Retires fallback and detached TLABs, increments `active_cycle_id`, snapshots non-`ALLOCATING` blocks into `sweep_blocks` (Young GC skips pure `GEN_OLD` blocks with `!has_young_allocs`, while sweeping `GEN_YOUNG` and mixed recycled `GEN_OLD` blocks), clears per-block `mark_bitmap` and `curr_line_bitmap` on sweepable blocks, and enables the SATB barrier (`satb_active = 1`).
2. **`RootScan`**: Executes handshake round 1, scans all 16 `GlobalRoots` shards, and — for Young cycles — scans dirty cards in `GEN_OLD` Immix blocks and `GEN_OLD` LOS objects to find old-to-young references.
3. **`Marking`**: Traces reachable objects from `mark_queue` (instance `ref_offsets` skipping `referent_offset`, reference arrays, and Rust `Trace` callbacks), setting bits in per-block `mark_bitmap` and `curr_line_bitmap`.
4. **`Remark`**: Executes handshake round 2 to drain remaining thread-local SATB buffers and stack roots, re-scans `GlobalRoots`, and drains transitive closure.
5. **`RefProcess` (5-Step Java Reference Processor)**: Processes both Rust `GcWeak` / `FlatWeak` slots and flat `java.lang.ref.Reference` objects while releasing `reference_lock` before transitive mark drains to prevent lock-order inversion with `cell::RwLock`:
   - **Step 1**: Clear unreachable `Soft` and `Weak` referents; record tentative owner enqueues.
   - **Step 2**: Discover unreachable `Final` referents, mark them alive (resurrection closure), and record tentative owner enqueues.
   - **Step 3**: Enqueue reachable `Soft` / `Weak` / `Final` owners onto `pending_refs` (strongly rooted via `GlobalRootSlot`).
   - **Step 4**: Process `Phantom` (clear referent) and Java 8 `PhantomRetained` (retain referent + closure) and enqueue reachable owners.
   - **Step 5**: Prune dead reference entries, wake `pending_wakers`, disable SATB (`satb_active = 0`), and enter `Sweeping`.
6. **`Sweeping` & `Finishing`**: Destroys dead `DropList` entries outside arena locks, updates exact live byte/object counts, promotes surviving young blocks once `age >= promotion_age`, clears dead `obj_start_bitmap` bits, publishes `curr_line_bitmap -> prev_line_bitmap`, returns recyclable blocks (`live_lines <= 234`) and empty blocks to the arena, sweeps Arena LOS and External LOS, and schedules a follow-up Full GC when old-generation occupancy or `full_collection_interval` warrants it.

### Write Barriers

- **Card-table write barrier (generational)**: Every store of a non-null reference into a heap object writes `CARD_DIRTY (0)` to the 512 B card covering the slot address (`card_table[(addr - arena_base) >> 9]` on Unix, `BlockHeader::cards` on Wasm/Windows/Miri, or `ExternalLosEntry::dirty_card`).
- **SATB pre-write barrier (concurrent marking)**: Guarded by a 1-byte load of `satb_active`. When active, the overwritten reference is recorded into the mutator's 256-entry thread-local `satb_buffer` (flushing to `mark_queue` when full), guaranteeing snapshot completeness without stopping mutators.

### Pacing, Mutator Assist & OOM Recovery

- **Proactive pacing**: Triggers Young GC before heap exhaustion based on allocation debt (`allocation_threshold`) and heap utilization.
- **Bounded assist & `make_room`**: When heap utilization exceeds 90% during TLAB refill, mutators not holding managed `cell::RwLock` guards (`!cell::has_guards()`) execute bounded cooperative `step()` work; at 100%, `make_room` runs Young -> Full -> Full recovery before returning `Error::OutOfMemory` (allowing the VM to throw a preallocated Java `OutOfMemoryError`).

### Execution Modes: Native vs. WebAssembly

| Aspect | Native (`unix` / `windows`) | WebAssembly (`wasm32-wasip3`, `wasm32`/`wasm64`) |
|---|---|---|
| Collector threads | 1..=8 background workers (`threads(0)` selects 1) | 0 background threads; cooperative `step()` at allocation/yield points |
| Heap backing | Contiguous arena on 64-bit Unix, 64 KiB-aligned slabs elsewhere | 64 KiB-aligned slab pool (`alloc_zeroed`) |
| Card table | Flat table for contiguous arenas, inline cards for slabs | Inline 128 B `BlockHeader::cards` |
| Handshake | Asynchronous per-slot CAS + safepoint poll | Direct cooperative scan of all slots (zero spin-wait) |
| Clocks | `CLOCK_MONOTONIC` / `Instant` | Host clock (WASIp3) or work-budget-only clockless mode (bare `wasm32`) |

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

- **Inline TLAB bump allocation (`new`, `newarray`, `anewarray`)**: Loads `tlab_cursor`/`tlab_limit`, performs a single unsigned bounds check (`next <= limit`), advances `tlab_cursor`, writes the 16-byte `ObjectHeader`, sets the `BlockHeader::obj_start_bitmap` bit non-atomically (the TLAB exclusively owns its active block), and zeroes the payload inline.
- **Inline write barriers (`putfield`, `putstatic`, `aastore`)**:
  1. 1-byte load of `*satb_active`; only when non-zero does the cold branch load the overwritten reference, spill live references to `FastShadowFrame`, and invoke `jit_fast_satb_barrier`.
  2. Plain or `volatile` atomic store.
  3. Card mark `*(card_table_bias + (slot_addr >> 9)) = 0` when storing a non-null reference inside the contiguous arena.
- **Loop-backedge safepoint polls**: Every backward branch checks `*safepoint_flag` (1 byte) and branches cold to spill live references into `FastShadowFrame` and call `jit_fast_safepoint_poll`.
- **Bytecode inlining & intrinsics**: `InlineProvider` inlines small callees (`<= 260` instructions, up to `MAX_INLINE_DEPTH = 2`) and lowers hot intrinsics (`System.nanoTime`, `Long/Integer.numberOfLeadingZeros`, `Math.min/max`, no-op `Object.<init>`) directly into Cranelift IR.
- **GC-safe async FFI slow paths (`ristretto_vm/src/fast_jit.rs`)**: Slow paths (`run_async_gc_safe`) flush the JIT TLAB and `ShadowFrame` (`jit_tlab_sync_out`), detach the `ExecutionContext` (`gc_ctx.detach_while`) before running `block_in_place` / `block_on` for async VM operations (class loading, monitors, OOM recovery), and re-sync the TLAB on return (`jit_tlab_sync_in`) so blocking slow paths never delay zero-STW GC handshakes.

---

## Parallel Mark/Sweep, G1-TAMS, Selective LOS Re-Zeroing & Fast JIT Optimizations

### Parallel Concurrent Marking & Sweeping (`ristretto_gc/src/collector.rs`)

- **Lock-free parallel marking**: `CycleStage::Marking` dispatches across all GC workers without holding `step_lock` (`active_markers` counter). Each worker claims batches of up to 256 roots into a thread-local DFS stack, traces `ReferenceArray`s 4 elements per iteration with a single `Acquire` fence on non-null quads, and flushes remaining work; the last active marker transitions to `Remark`.
- **Lock-free parallel sweeping & O(1) bitwise bitmap cleanup**: `CycleStage::Sweeping` claims 32-block batches in parallel (`active_sweepers`). Dead `obj_start_bitmap` entries are cleared in 64 word-wise `starts & marks` stores (`sweep_and_optionally_promote_block_objects`) with zero per-object atomic RMWs.
- **Smart young block promotion**: A surviving young block promotes to `GEN_OLD` only when `age >= promotion_age` **and** (`dead_objs == 0 || live_lines >= 128`). Sparse young blocks reset `age = 0` and remain in the young generation so their holes continue to be recycled instead of inflating the old generation.
- **64-bit chunked dirty-card scans (`arena.rs`, `collector.rs`)**: `scan_and_clear_dirty_cards` loads 8 card bytes at a time into a `u64`, skipping clean 4 KiB chunks in a single comparison against `CLEAN_WORD`. For old Arena LOS `ReferenceArray`s, `trace_los_card_for_young` slices directly to the 512 B element subrange covered by each dirty card.

### Post-`RootScan` G1-TAMS & Lock-Free SATB Pre-Filtering

- Immediately after the `RootScan` handshake completes, the collector publishes `tams_cycle_id = cycle_id` (`Release`). Every Immix block, Arena LOS span, and External LOS entry acquired thereafter is stamped with `tams_cycle_id` and treated as implicitly black for the remainder of the cycle.
- `mark_header_one` and `satb_record_slow` filter out `tams_cycle_id >= cycle_id`, already-marked granules/LOS spans, and `GEN_OLD` objects during Young cycles completely lock-free before touching `satb_buffer` or `mark_queue`. Full `satb_buffer` flushes drain into a stack-allocated `[MarkPtr; 256]` array with zero heap allocation.

### Physical Occupancy Pacing & Selective LOS Re-Zeroing (`arena.rs`, `tlab.rs`)

- **Adaptive threshold & physical block-occupancy pacing**: When left at its 8 MiB default on bounded heaps, `allocation_threshold` scales to `clamp(45% * max_heap_bytes, 256 KiB, 32 MiB)`. Young GC also triggers proactively when physical committed blocks reach 45% of `max_heap_bytes`, and post-Young GC schedules a Full GC if live bytes exceed 55% or committed bytes exceed 70%.
- **Lock-free JIT LOS fast path**: `ExecutionContext::jit_try_alloc_los_flat` bypasses the `slot.tlab` mutex and TLAB sync when heap headroom exists and `safepoint_flag == 0`.
- **L3-hot concurrent pre-zeroing & selective card-tracked re-zeroing**: Reclaimed 1-block Arena LOS spans are pre-zeroed outside the `arena.contiguous` lock in 32-block L3-hot chunks and pushed to `free_singles_zeroed`. Dead `GEN_YOUNG` 1-block `ReferenceArray` spans that began fully zeroed with clean cards (`DIRTY_WAS_FULLY_ZEROED`) re-zero only the 16-byte `ObjectHeader` plus dirty 512 B payload cards (scanned 8 cards per `u64` word) — sound because every non-null reference store dirties its card and young-generation cards are never cleared before reclamation.

### Fast JIT Compile-Time Constant Folding & Branchless Card Marks

- `VmInlineProvider` (`ristretto_vm/src/jit.rs`) resolves instance field offsets/volatility (`ResolvedInstanceField`), initialized static field `StaticFieldStorage::raw` pointers (`ResolvedStaticField`), and constant instance allocation sizes at compile time, eliminating `FieldIc`/`StaticIc` loads and branches while preserving JVMS `final`-field write checks.
- Small constant payloads (`<= 64 B`) unroll inline zeroing into straight-line 8-byte stores, and `obj_start_bitmap` bit indexing lowers to compact shifts.
- On Unix contiguous arenas (`FlatHeapAbi::arena_always_contiguous`), reference stores into final in-arena classes emit a 2-instruction unconditional branchless card mark (`ushr_imm 9; iadd card_table_bias; store 0`).

---

## Performance Benchmarks

See [benchmarks/gc/PERFORMANCE.md](../benchmarks/gc/PERFORMANCE.md) for measured saturation throughput, scheduled-arrival tail latency (p99.9 / p99.99), peak RSS, zero-STW pause audits, and SVG comparison graphs against all six OpenJDK 25 GC implementations (`Serial`, `Parallel`, `G1`, `ZGC`, `Shenandoah`, `Generational Shenandoah`) as well as `wasm32-wasip3` / Wasmtime cooperative GC measurements.
