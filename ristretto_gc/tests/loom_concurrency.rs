//! Exhaustive Loom concurrency model tests for `ristretto_gc` synchronization protocols:
//! 1. Generational card-table Dekker protocol (field store + card dirty vs card clear + scan)
//! 2. Zero-STW handshake state machine (`MUTATOR_DETACHED` / `MUTATOR_ATTACHED` / `MUTATOR_SCANNING`)
//! 3. Guarded mark-barrier admission (`MARK_BARRIERS_OPEN`) and weak-upgrade/handle-recovery vs sweep
//! 4. Sparse `GEN_OLD` recyclable block acquisition (`state` / `has_young_allocs`) vs Young GC snapshot
//!
//! Run with:
//! `RUSTFLAGS="--cfg loom" cargo test --release -p ristretto_gc --test loom_concurrency`

#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::Mutex;
use loom::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering, fence};
use loom::thread;

const CARD_DIRTY: u8 = 0;
const CARD_CLEAN: u8 = 1;

const MUTATOR_DETACHED: u32 = 0;
const MUTATOR_SCANNING: u32 = u32::MAX;

const BLOCK_STATE_FULL: u8 = 2;
const BLOCK_STATE_RECYCLABLE: u8 = 3;
const BLOCK_STATE_ALLOCATING: u8 = 1;

const MARK_BARRIERS_OPEN: usize = 1 << (usize::BITS - 1);

/// Verifies the generational card-table Dekker protocol:
///
/// - Mutator stores a young reference into an old object's field, executes a `SeqCst` fence,
///   then observes/dirties the card (`CARD_DIRTY`) if not already dirty.
/// - Collector observes `CARD_DIRTY`, clears the card to `CARD_CLEAN`, executes a `SeqCst` fence,
///   then scans the old object's field.
///
/// Across every possible weak-memory interleaving, EITHER the collector observes the newly stored
/// young pointer during this scan, OR the card remains `CARD_DIRTY` for the Remark/next scan.
#[test]
fn card_table_dekker_protocol_never_misses_old_to_young_store() {
    loom::model(|| {
        let field = Arc::new(AtomicUsize::new(0));
        // Card starts dirty (e.g. from an earlier unrelated write on the same 512-byte card),
        // which is the hardest Dekker case because the mutator's fast-path conditional check
        // `if card != CARD_DIRTY` could race with the collector's `card = CARD_CLEAN` store.
        let card = Arc::new(AtomicU8::new(CARD_DIRTY));

        let m_field = Arc::clone(&field);
        let m_card = Arc::clone(&card);
        let mutator = thread::spawn(move || {
            m_field.store(1, Ordering::Release);
            fence(Ordering::SeqCst);
            if m_card.load(Ordering::SeqCst) != CARD_DIRTY {
                m_card.store(CARD_DIRTY, Ordering::Release);
            }
        });

        let c_field = Arc::clone(&field);
        let c_card = Arc::clone(&card);
        let collector = thread::spawn(move || {
            let mut observed_young = false;
            if c_card.load(Ordering::Acquire) == CARD_DIRTY {
                c_card.store(CARD_CLEAN, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                if c_field.load(Ordering::Acquire) == 1 {
                    observed_young = true;
                    c_card.store(CARD_DIRTY, Ordering::Release);
                }
            }
            observed_young
        });

        mutator.join().unwrap();
        let observed_young = collector.join().unwrap();
        let final_card = card.load(Ordering::Acquire);

        assert!(
            observed_young || final_card == CARD_DIRTY,
            "Dekker violation: young store missed by collector AND card ended CLEAN"
        );
    });
}

/// Verifies mutual exclusion and root visibility for the zero-STW thread-local handshake state
/// machine (`MUTATOR_DETACHED` <-> `MUTATOR_ATTACHED` vs collector `MUTATOR_DETACHED` -> `MUTATOR_SCANNING`).
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "models full mutator attach/detach/safepoint and collector handshake state machine"
)]
fn handshake_attached_detached_scanning_mutual_exclusion_and_root_visibility() {
    struct Slot {
        state: AtomicU32,
        safepoint_flag: AtomicU8,
        acked_epoch: AtomicU32,
        root: AtomicUsize,
        scanning_now: AtomicBool,
        attached_now: AtomicBool,
    }

    loom::model(|| {
        let slot = Arc::new(Slot {
            state: AtomicU32::new(MUTATOR_DETACHED),
            safepoint_flag: AtomicU8::new(0),
            acked_epoch: AtomicU32::new(0),
            root: AtomicUsize::new(0),
            scanning_now: AtomicBool::new(false),
            attached_now: AtomicBool::new(false),
        });

        let m_slot = Arc::clone(&slot);
        let mutator = thread::spawn(move || {
            // Attach: spin while collector holds MUTATOR_SCANNING, then transition 0 -> 1.
            let mut cur = m_slot.state.load(Ordering::Acquire);
            loop {
                if cur == MUTATOR_SCANNING {
                    thread::yield_now();
                    cur = m_slot.state.load(Ordering::Acquire);
                    continue;
                }
                match m_slot.state.compare_exchange_weak(
                    cur,
                    cur + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(obs) => cur = obs,
                }
            }

            // Mutual exclusion check while attached.
            assert!(
                !m_slot.scanning_now.load(Ordering::Acquire),
                "collector entered SCANNING while mutator was ATTACHED"
            );
            m_slot.attached_now.store(true, Ordering::Release);

            // Publish a stack root while attached.
            m_slot.root.store(42, Ordering::Release);

            // Poll safepoint if requested (self-acknowledge path).
            let mut self_scanned_root = 0usize;
            if m_slot.safepoint_flag.load(Ordering::Acquire) != 0 {
                if m_slot.acked_epoch.load(Ordering::Acquire) < 1 {
                    self_scanned_root = m_slot.root.load(Ordering::Acquire);
                    m_slot.acked_epoch.store(1, Ordering::Release);
                }
                m_slot.safepoint_flag.store(0, Ordering::Release);
            }

            m_slot.attached_now.store(false, Ordering::Release);

            // Detach: transition 1 -> 0.
            let mut cur = m_slot.state.load(Ordering::Acquire);
            loop {
                if cur == MUTATOR_DETACHED || cur == MUTATOR_SCANNING {
                    break;
                }
                match m_slot.state.compare_exchange_weak(
                    cur,
                    cur - 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(obs) => cur = obs,
                }
            }
            self_scanned_root
        });

        let c_slot = Arc::clone(&slot);
        let collector = thread::spawn(move || {
            let target_epoch = 1u32;
            c_slot.safepoint_flag.store(1, Ordering::Release);

            let mut collector_scanned_root = 0usize;
            loop {
                if c_slot.acked_epoch.load(Ordering::Acquire) >= target_epoch {
                    break;
                }
                if c_slot
                    .state
                    .compare_exchange(
                        MUTATOR_DETACHED,
                        MUTATOR_SCANNING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    assert!(
                        !c_slot.attached_now.load(Ordering::Acquire),
                        "mutator remained ATTACHED while collector held SCANNING"
                    );
                    c_slot.scanning_now.store(true, Ordering::Release);
                    if c_slot.acked_epoch.load(Ordering::Acquire) < target_epoch {
                        collector_scanned_root = c_slot.root.load(Ordering::Acquire);
                        c_slot.acked_epoch.store(target_epoch, Ordering::Release);
                    }
                    c_slot.safepoint_flag.store(0, Ordering::Release);
                    c_slot.scanning_now.store(false, Ordering::Release);
                    c_slot.state.store(MUTATOR_DETACHED, Ordering::Release);
                    break;
                }
                thread::yield_now();
            }
            collector_scanned_root
        });

        let self_root = mutator.join().unwrap();
        let collector_root = collector.join().unwrap();

        assert_eq!(slot.acked_epoch.load(Ordering::Acquire), 1);
        assert_eq!(slot.state.load(Ordering::Acquire), MUTATOR_DETACHED);
        // At most one side performed the epoch-1 scan, and if mutator had already published
        // the root before the scan ran, it was observed cleanly without tearing.
        assert!(self_root == 0 || collector_root == 0);
        assert!(self_root == 0 || self_root == 42);
        assert!(collector_root == 0 || collector_root == 42);
    });
}

/// Verifies nested attach depth (`0 -> 1 -> 2 -> 1 -> 0`) prevents the collector from claiming
/// `MUTATOR_SCANNING` until the outermost attach guard detaches.
#[test]
fn nested_attach_depth_blocks_scanning_until_outermost_detach() {
    loom::model(|| {
        let state = Arc::new(AtomicU32::new(1)); // Already attached at depth 1.
        let inner_active = Arc::new(AtomicBool::new(true));

        let m_state = Arc::clone(&state);
        let m_active = Arc::clone(&inner_active);
        let mutator = thread::spawn(move || {
            // Nested attach: 1 -> 2.
            let prev = m_state.fetch_add(1, Ordering::AcqRel);
            assert_eq!(prev, 1);
            // Nested detach: 2 -> 1 (still attached!).
            let prev = m_state.fetch_sub(1, Ordering::AcqRel);
            assert_eq!(prev, 2);
            // Outer scope is STILL active until we decrement 1 -> 0.
            m_active.store(false, Ordering::Release);
            let prev = m_state.fetch_sub(1, Ordering::AcqRel);
            assert_eq!(prev, 1);
        });

        let c_state = Arc::clone(&state);
        let c_active = Arc::clone(&inner_active);
        let collector = thread::spawn(move || {
            loop {
                if c_state
                    .compare_exchange(
                        MUTATOR_DETACHED,
                        MUTATOR_SCANNING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    assert!(
                        !c_active.load(Ordering::Acquire),
                        "collector claimed SCANNING before outermost detach"
                    );
                    c_state.store(MUTATOR_DETACHED, Ordering::Release);
                    break;
                }
                thread::yield_now();
            }
        });

        mutator.join().unwrap();
        collector.join().unwrap();
        assert_eq!(state.load(Ordering::Acquire), MUTATOR_DETACHED);
    });
}

/// Verifies the mark-barrier admission gate (`MARK_BARRIERS_OPEN` + in-flight count) paired with
/// `mark_queue` closure in `close_mark_barriers`: no admitted mutator barrier can publish mark
/// work after `close_mark_barriers` completes and turns off `satb_active`.
#[test]
fn mark_barrier_admission_never_publishes_after_closure() {
    struct MarkGate {
        satb_active: AtomicU8,
        active_mark_barriers: AtomicUsize,
        queue: Mutex<Vec<usize>>,
        closed: AtomicBool,
    }

    loom::model(|| {
        let gate = Arc::new(MarkGate {
            satb_active: AtomicU8::new(1),
            active_mark_barriers: AtomicUsize::new(MARK_BARRIERS_OPEN),
            queue: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        });

        let m_gate = Arc::clone(&gate);
        let mutator = thread::spawn(move || {
            if m_gate.satb_active.load(Ordering::Acquire) == 0 {
                return false;
            }
            // Admit barrier atomically against the same word closed by collector.
            let mut state = m_gate.active_mark_barriers.load(Ordering::Acquire);
            let admitted = loop {
                if state & MARK_BARRIERS_OPEN == 0 {
                    break false;
                }
                match m_gate.active_mark_barriers.compare_exchange_weak(
                    state,
                    state + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break true,
                    Err(obs) => state = obs,
                }
            };
            if !admitted {
                return false;
            }
            assert!(
                !m_gate.closed.load(Ordering::Acquire),
                "admitted mutator observed mark phase already closed"
            );
            m_gate.queue.lock().unwrap().push(0xCAFE);
            m_gate.active_mark_barriers.fetch_sub(1, Ordering::Release);
            true
        });

        let c_gate = Arc::clone(&gate);
        let collector = thread::spawn(move || {
            let mut drained = Vec::new();
            loop {
                {
                    let mut q = c_gate.queue.lock().unwrap();
                    drained.extend(q.drain(..));
                }
                let q = c_gate.queue.lock().unwrap();
                if q.is_empty()
                    && c_gate
                        .active_mark_barriers
                        .compare_exchange(
                            MARK_BARRIERS_OPEN,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                {
                    c_gate.satb_active.store(0, Ordering::Release);
                    c_gate.closed.store(true, Ordering::Release);
                    break;
                }
                drop(q);
                thread::yield_now();
            }
            drained
        });

        let published = mutator.join().unwrap();
        let drained = collector.join().unwrap();
        if published {
            assert_eq!(
                drained,
                vec![0xCAFE],
                "published SATB record was stranded after mark barrier closure"
            );
        }
        assert!(gate.queue.lock().unwrap().is_empty());
    });
}

/// Verifies handle/weak recovery synchronization against concurrent reference clearing & sweep:
/// - Collector clears an unmarked weak/handle entry under `reference_lock`, then sweeps (`reclaimed = true`).
/// - Mutator tries to recover/upgrade under `reference_lock`: if recovery succeeds, it marks the
///   target live (`shaded = true`) before releasing `reference_lock`, preventing reclamation!
#[test]
fn handle_recovery_and_weak_upgrade_never_return_reclaimed_object() {
    struct RefState {
        reference_lock: Mutex<()>,
        cleared: AtomicBool,
        shaded: AtomicBool,
        reclaimed: AtomicBool,
    }

    loom::model(|| {
        let state = Arc::new(RefState {
            reference_lock: Mutex::new(()),
            cleared: AtomicBool::new(false),
            shaded: AtomicBool::new(false),
            reclaimed: AtomicBool::new(false),
        });

        let m_state = Arc::clone(&state);
        let mutator = thread::spawn(move || {
            let _guard = m_state.reference_lock.lock().unwrap();
            if m_state.cleared.load(Ordering::Acquire) {
                return false;
            }
            // Shade before releasing `reference_lock` so sweep sees the target live.
            m_state.shaded.store(true, Ordering::Release);
            assert!(
                !m_state.reclaimed.load(Ordering::Acquire),
                "upgraded target was already reclaimed"
            );
            true
        });

        let c_state = Arc::clone(&state);
        let collector = thread::spawn(move || {
            let should_sweep = {
                let _guard = c_state.reference_lock.lock().unwrap();
                if c_state.shaded.load(Ordering::Acquire) {
                    false
                } else {
                    c_state.cleared.store(true, Ordering::Release);
                    true
                }
            };
            if should_sweep {
                c_state.reclaimed.store(true, Ordering::Release);
            }
            should_sweep
        });

        let upgraded = mutator.join().unwrap();
        let swept = collector.join().unwrap();
        assert!(
            !(upgraded && swept),
            "use-after-free: target was both upgraded and swept"
        );
    });
}

/// Verifies the sparse `GEN_OLD` block recycling acquisition protocol (`pop_recyclable_matching`
/// vs `begin_cycle_locked(Young)`):
///
/// - Mutator pops a sparse `GEN_OLD` block from `recyclable_old_blocks`, writes
///   `state = BLOCK_STATE_ALLOCATING` (Release) BEFORE `has_young_allocs = true` (Release),
///   allocates while `allocating_active == true`, then retires (`state = BLOCK_STATE_FULL`).
/// - Collector runs `begin_cycle_locked(Young)`: loads `has_young_allocs` (Acquire) BEFORE
///   loading `state` (Acquire), and only places the block into `sweep_blocks` if
///   `has_young && state != BLOCK_STATE_ALLOCATING`.
///
/// Exhaustively proves that a newly claimed sparse `GEN_OLD` block is NEVER swept concurrently
/// with mutator allocation!
#[test]
fn old_gen_recycle_acquire_never_races_with_young_sweep_snapshot() {
    struct OldBlock {
        state: AtomicU8,
        has_young_allocs: AtomicBool,
        allocating_active: AtomicBool,
        retired: AtomicBool,
    }

    loom::model(|| {
        let blk = Arc::new(OldBlock {
            state: AtomicU8::new(BLOCK_STATE_RECYCLABLE),
            has_young_allocs: AtomicBool::new(false),
            allocating_active: AtomicBool::new(false),
            retired: AtomicBool::new(false),
        });

        let m_blk = Arc::clone(&blk);
        let mutator = thread::spawn(move || {
            // `pop_recyclable_matching` order: `state = ALLOCATING` BEFORE `has_young_allocs = true`.
            m_blk.state.store(BLOCK_STATE_ALLOCATING, Ordering::Release);
            m_blk.has_young_allocs.store(true, Ordering::Release);

            m_blk.allocating_active.store(true, Ordering::Release);
            // Simulate allocation work, then retire block.
            m_blk.allocating_active.store(false, Ordering::Release);
            m_blk.retired.store(true, Ordering::Release);
            m_blk.state.store(BLOCK_STATE_FULL, Ordering::Release);
        });

        let c_blk = Arc::clone(&blk);
        let collector = thread::spawn(move || {
            // `begin_cycle_locked(Young)` order: load `has_young_allocs` BEFORE `state`.
            let has_young = c_blk.has_young_allocs.load(Ordering::Acquire);
            let st = c_blk.state.load(Ordering::Acquire);
            if st == BLOCK_STATE_ALLOCATING {
                return false;
            }
            if has_young {
                // If selected for `sweep_blocks`, the mutator MUST have already finished
                // allocating and retired this block!
                assert!(
                    !c_blk.allocating_active.load(Ordering::Acquire),
                    "young sweep selected a recycled GEN_OLD block while mutator was allocating"
                );
                assert!(
                    c_blk.retired.load(Ordering::Acquire),
                    "young sweep selected an unretired recycled GEN_OLD block"
                );
                return true;
            }
            false
        });

        mutator.join().unwrap();
        let _swept = collector.join().unwrap();
    });
}
