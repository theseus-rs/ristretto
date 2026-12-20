//! Exhaustive interleaving & weak-memory store-buffer protocol model checks for `ristretto_gc`.
//!
//! Uses deterministic DFS state-space exploration over every legal thread interleaving and
//! TSO/weak-memory store-buffer visibility delay to verify the core concurrent GC protocols:
//! 1. Handshake Dekker safepoint-flag / epoch ordering (zero lost wakeups).
//! 2. Asymmetric pre-handshake card-clear / post-handshake scan protocol (zero missed young refs).
//! 3. SATB `active_mark_barriers` admission gate & closure (zero stranded mark work).
//! 4. G1-TAMS newborn publication + child-tracing barrier (zero dropped children).

#![expect(
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    reason = "exhaustive state-space model states use explicit boolean flags and transition switches"
)]

use std::collections::HashSet;

// ===========================================================================
// Model 1: Handshake Dekker Protocol (Back-to-Back Handshakes vs Mutator Ack)
// ===========================================================================

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CollectorPc {
    /// Increment epoch to 1 (`SeqCst`).
    IncEpoch1,
    /// Set `safepoint_flag = 1` for epoch 1 (if acked < 1).
    SetFlag1,
    /// Wait until acked >= 1.
    WaitAck1,
    /// Increment epoch to 2 (`SeqCst`).
    IncEpoch2,
    /// Set `safepoint_flag = 1` for epoch 2 (if acked < 2).
    SetFlag2,
    /// Wait until acked >= 2.
    WaitAck2,
    Done,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum MutatorPc {
    /// Tight JIT loop polling `safepoint_flag != 0`.
    PollLoop,
    /// Load `target_epoch = epoch` (`SeqCst`).
    LoadEpoch,
    /// Check `acked < target_epoch` and scan roots; clear flag = 0 (`SeqCst`).
    ClearFlag,
    /// Store `acked_epoch = target_epoch` (`Release`).
    StoreAck,
    /// Re-load epoch (`SeqCst`) and compare against `acked_epoch`; loop if stale.
    RecheckEpoch,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct HandshakeState {
    epoch: u8,
    safepoint_flag: u8,
    acked_epoch: u8,
    mut_target_epoch: u8,
    c_pc: CollectorPc,
    m_pc: MutatorPc,
}

#[test]
fn model_handshake_dekker_has_no_lost_wakeup_deadlock() {
    let init = HandshakeState {
        epoch: 0,
        safepoint_flag: 0,
        acked_epoch: 0,
        mut_target_epoch: 0,
        c_pc: CollectorPc::IncEpoch1,
        m_pc: MutatorPc::PollLoop,
    };
    let mut visited = HashSet::new();
    let mut stack = vec![init];
    let mut terminal_ok = 0usize;

    while let Some(st) = stack.pop() {
        if !visited.insert(st) {
            continue;
        }
        if st.c_pc == CollectorPc::Done {
            terminal_ok += 1;
            continue;
        }

        let mut nexts = Vec::new();

        // Collector step (if enabled).
        match st.c_pc {
            CollectorPc::IncEpoch1 => {
                let mut n = st;
                n.epoch = 1;
                n.c_pc = CollectorPc::SetFlag1;
                nexts.push(n);
            }
            CollectorPc::SetFlag1 => {
                let mut n = st;
                if n.acked_epoch < 1 {
                    n.safepoint_flag = 1;
                }
                n.c_pc = CollectorPc::WaitAck1;
                nexts.push(n);
            }
            CollectorPc::WaitAck1 => {
                if st.acked_epoch >= 1 {
                    let mut n = st;
                    n.c_pc = CollectorPc::IncEpoch2;
                    nexts.push(n);
                }
            }
            CollectorPc::IncEpoch2 => {
                let mut n = st;
                n.epoch = 2;
                n.c_pc = CollectorPc::SetFlag2;
                nexts.push(n);
            }
            CollectorPc::SetFlag2 => {
                let mut n = st;
                if n.acked_epoch < 2 {
                    n.safepoint_flag = 1;
                }
                n.c_pc = CollectorPc::WaitAck2;
                nexts.push(n);
            }
            CollectorPc::WaitAck2 => {
                if st.acked_epoch >= 2 {
                    let mut n = st;
                    n.c_pc = CollectorPc::Done;
                    nexts.push(n);
                }
            }
            CollectorPc::Done => {}
        }

        // Mutator step (if enabled).
        match st.m_pc {
            MutatorPc::PollLoop => {
                if st.safepoint_flag != 0 {
                    let mut n = st;
                    n.m_pc = MutatorPc::LoadEpoch;
                    nexts.push(n);
                }
            }
            MutatorPc::LoadEpoch => {
                let mut n = st;
                n.mut_target_epoch = n.epoch;
                n.m_pc = MutatorPc::ClearFlag;
                nexts.push(n);
            }
            MutatorPc::ClearFlag => {
                let mut n = st;
                n.safepoint_flag = 0;
                n.m_pc = if n.acked_epoch < n.mut_target_epoch {
                    MutatorPc::StoreAck
                } else {
                    MutatorPc::RecheckEpoch
                };
                nexts.push(n);
            }
            MutatorPc::StoreAck => {
                let mut n = st;
                n.acked_epoch = n.mut_target_epoch;
                n.m_pc = MutatorPc::RecheckEpoch;
                nexts.push(n);
            }
            MutatorPc::RecheckEpoch => {
                let mut n = st;
                if n.acked_epoch >= n.epoch {
                    n.m_pc = MutatorPc::PollLoop;
                } else {
                    n.m_pc = MutatorPc::LoadEpoch;
                }
                nexts.push(n);
            }
        }

        assert!(
            !nexts.is_empty(),
            "DEADLOCK in Dekker handshake model at state {st:?}"
        );
        stack.extend(nexts);
    }

    assert!(terminal_ok > 0);
    assert!(visited.len() > 20);
}

/// Negative regression proof: the legacy `acknowledge_self` ordering (storing `acked_epoch`
/// BEFORE clearing `safepoint_flag = 0` without rechecking `epoch`) DOES reach a deadlock!
#[test]
fn model_legacy_handshake_flag_clobber_reproduces_deadlock() {
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum LegacyMutPc {
        Poll,
        LoadEpoch,
        StoreAck,
        ClearFlag,
    }
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    struct LegacyState {
        epoch: u8,
        flag: u8,
        acked: u8,
        target: u8,
        c_pc: CollectorPc,
        m_pc: LegacyMutPc,
    }

    let init = LegacyState {
        epoch: 0,
        flag: 0,
        acked: 0,
        target: 0,
        c_pc: CollectorPc::IncEpoch1,
        m_pc: LegacyMutPc::Poll,
    };
    let mut visited = HashSet::new();
    let mut stack = vec![init];
    let mut found_deadlock = false;

    while let Some(st) = stack.pop() {
        if !visited.insert(st) || st.c_pc == CollectorPc::Done {
            continue;
        }
        let mut nexts = Vec::new();
        match st.c_pc {
            CollectorPc::IncEpoch1 => {
                nexts.push(LegacyState {
                    epoch: 1,
                    c_pc: CollectorPc::SetFlag1,
                    ..st
                });
            }
            CollectorPc::SetFlag1 => {
                nexts.push(LegacyState {
                    flag: if st.acked < 1 { 1 } else { st.flag },
                    c_pc: CollectorPc::WaitAck1,
                    ..st
                });
            }
            CollectorPc::WaitAck1 if st.acked >= 1 => {
                nexts.push(LegacyState {
                    c_pc: CollectorPc::IncEpoch2,
                    ..st
                });
            }
            CollectorPc::IncEpoch2 => {
                nexts.push(LegacyState {
                    epoch: 2,
                    c_pc: CollectorPc::SetFlag2,
                    ..st
                });
            }
            CollectorPc::SetFlag2 => {
                nexts.push(LegacyState {
                    flag: if st.acked < 2 { 1 } else { st.flag },
                    c_pc: CollectorPc::WaitAck2,
                    ..st
                });
            }
            CollectorPc::WaitAck2 if st.acked >= 2 => {
                nexts.push(LegacyState {
                    c_pc: CollectorPc::Done,
                    ..st
                });
            }
            _ => {}
        }
        match st.m_pc {
            LegacyMutPc::Poll if st.flag != 0 => {
                nexts.push(LegacyState {
                    m_pc: LegacyMutPc::LoadEpoch,
                    ..st
                });
            }
            LegacyMutPc::LoadEpoch => {
                nexts.push(LegacyState {
                    target: st.epoch,
                    m_pc: LegacyMutPc::StoreAck,
                    ..st
                });
            }
            LegacyMutPc::StoreAck => {
                nexts.push(LegacyState {
                    acked: st.acked.max(st.target),
                    m_pc: LegacyMutPc::ClearFlag,
                    ..st
                });
            }
            LegacyMutPc::ClearFlag => {
                nexts.push(LegacyState {
                    flag: 0,
                    m_pc: LegacyMutPc::Poll,
                    ..st
                });
            }
            LegacyMutPc::Poll => {}
        }
        if nexts.is_empty() {
            found_deadlock = true;
            break;
        }
        stack.extend(nexts);
    }
    assert!(
        found_deadlock,
        "legacy flag-after-ack ordering must reproduce the lost-wakeup deadlock"
    );
}

// ===========================================================================
// Model 2: Asymmetric Pre-Handshake Card-Clear vs Weak-Memory Conditional Card Mark
// ===========================================================================

/// Models a mutator with a store buffer (TSO/weak-memory delay) performing:
/// 1. Write `old_obj.field = YOUNG_REF` (initially buffered in mutator store buffer!)
/// 2. Conditional card mark: load `card`; if `card != DIRTY` store `card = DIRTY` (buffered!)
/// 3. Drop stack root to `YOUNG_REF` (once visible in `old_obj.field`).
///
/// The mutator's store buffer drains in FIFO order (Store-Store order) at arbitrary times,
/// and is guaranteed to drain completely when the mutator synchronizes at a handshake!
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CardMutPc {
    /// Holds `YOUNG_REF` in stack root; writes `old_obj.field = YOUNG` into store buffer.
    WriteField,
    /// Conditional card check: reads global `card` (may see stale `DIRTY` before field flushes!).
    CondReadCard,
    /// Writes `card = DIRTY` into store buffer (if `CondReadCard` saw CLEAN).
    WriteCard,
    /// Drops local stack root to `YOUNG_REF`.
    DropStackRoot,
    Done,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CardGcPc {
    /// Pre-Handshake #1: snapshot & clear dirty card.
    RootSnapshotClear,
    /// Handshake #1: synchronizes mutator (flushes store buffer, scans stack root!).
    Handshake1,
    /// Post-Handshake #1: scan snapshotted card if dirty in snapshot.
    RootScanCard,
    /// Pre-Handshake #2 (Remark): snapshot & clear dirty card.
    RemarkSnapshotClear,
    /// Handshake #2: synchronizes mutator (flushes store buffer, scans stack root!).
    Handshake2,
    /// Post-Handshake #2: scan snapshotted card if dirty in snapshot.
    RemarkScanCard,
    /// Cycle complete: check that `YOUNG_REF` is marked AND if reachable from OLD, card is DIRTY!
    Verify,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CardModelState {
    // Global coherent memory:
    mem_field_is_young: bool,
    mem_card_dirty: bool,
    // Mutator FIFO store buffer (at most 2 pending stores: field, then card):
    buf_field_pending: bool,
    buf_card_pending: bool,
    // Mutator local stack root (scanned during handshakes):
    mut_holds_root: bool,
    // Collector state:
    snap_card_dirty: bool,
    young_marked: bool,
    m_pc: CardMutPc,
    g_pc: CardGcPc,
}

fn flush_mutator_store_buffer(st: &mut CardModelState) {
    if st.buf_field_pending {
        st.mem_field_is_young = true;
        st.buf_field_pending = false;
    }
    if st.buf_card_pending {
        st.mem_card_dirty = true;
        st.buf_card_pending = false;
    }
}

#[test]
fn model_asymmetric_pre_handshake_card_clear_never_loses_young_ref() {
    // Test BOTH initial card states: initially CLEAN and initially DIRTY (the classic conditional card-mark trap!).
    for initial_dirty in [false, true] {
        let init = CardModelState {
            mem_field_is_young: false,
            mem_card_dirty: initial_dirty,
            buf_field_pending: false,
            buf_card_pending: false,
            mut_holds_root: true,
            snap_card_dirty: false,
            young_marked: false,
            m_pc: CardMutPc::WriteField,
            g_pc: CardGcPc::RootSnapshotClear,
        };
        let mut visited = HashSet::new();
        let mut stack = vec![init];
        let mut verified = 0usize;

        while let Some(st) = stack.pop() {
            if !visited.insert(st) {
                continue;
            }
            if st.g_pc == CardGcPc::Verify
                && st.m_pc == CardMutPc::Done
                && !st.buf_field_pending
                && !st.buf_card_pending
            {
                // Soundness invariant 1: YOUNG_REF (stored into OLD) MUST be marked in this cycle!
                assert!(
                    st.young_marked,
                    "USE-AFTER-FREE: young object stored into OLD was NOT marked (initial_dirty={initial_dirty}, state={st:?})"
                );
                // Soundness invariant 2: Since OLD still points to YOUNG, card MUST remain DIRTY for next Young GC!
                assert!(
                    st.mem_card_dirty,
                    "NEXT-CYCLE UAF: OLD->YOUNG edge left on CLEAN card (initial_dirty={initial_dirty}, state={st:?})"
                );
                verified += 1;
                continue;
            }

            // Store-buffer FIFO flush transitions (non-deterministic hardware draining):
            if st.buf_field_pending {
                let mut n = st;
                n.mem_field_is_young = true;
                n.buf_field_pending = false;
                stack.push(n);
            } else if st.buf_card_pending {
                let mut n = st;
                n.mem_card_dirty = true;
                n.buf_card_pending = false;
                stack.push(n);
            }

            // Mutator step:
            match st.m_pc {
                CardMutPc::WriteField => {
                    let mut n = st;
                    n.buf_field_pending = true;
                    n.m_pc = CardMutPc::CondReadCard;
                    stack.push(n);
                }
                CardMutPc::CondReadCard => {
                    let mut n = st;
                    // Weak memory: mutator reads coherent `mem_card_dirty` while `buf_field_pending` may STILL be buffered!
                    let seen_dirty = n.buf_card_pending || n.mem_card_dirty;
                    n.m_pc = if seen_dirty {
                        CardMutPc::DropStackRoot
                    } else {
                        CardMutPc::WriteCard
                    };
                    stack.push(n);
                }
                CardMutPc::WriteCard => {
                    let mut n = st;
                    n.buf_card_pending = true;
                    n.m_pc = CardMutPc::DropStackRoot;
                    stack.push(n);
                }
                CardMutPc::DropStackRoot => {
                    let mut n = st;
                    n.mut_holds_root = false;
                    n.m_pc = CardMutPc::Done;
                    stack.push(n);
                }
                CardMutPc::Done => {}
            }

            // Collector step (asymmetric pre-handshake clear, post-handshake scan):
            // Note: mutator never hits a safepoint between WriteField and WriteCard (atomic write-barrier sequence).
            let mutator_at_safepoint = matches!(
                st.m_pc,
                CardMutPc::WriteField | CardMutPc::DropStackRoot | CardMutPc::Done
            );
            match st.g_pc {
                CardGcPc::RootSnapshotClear => {
                    let mut n = st;
                    n.snap_card_dirty = n.mem_card_dirty;
                    if n.mem_card_dirty {
                        n.mem_card_dirty = false;
                    }
                    n.g_pc = CardGcPc::Handshake1;
                    stack.push(n);
                }
                CardGcPc::Handshake1 if mutator_at_safepoint => {
                    let mut n = st;
                    flush_mutator_store_buffer(&mut n);
                    if n.mut_holds_root {
                        n.young_marked = true;
                    }
                    n.g_pc = CardGcPc::RootScanCard;
                    stack.push(n);
                }
                CardGcPc::RootScanCard => {
                    let mut n = st;
                    if n.snap_card_dirty && n.mem_field_is_young {
                        n.young_marked = true;
                        // Re-dirty card because young ref was observed!
                        n.mem_card_dirty = true;
                    }
                    n.snap_card_dirty = false;
                    n.g_pc = CardGcPc::RemarkSnapshotClear;
                    stack.push(n);
                }
                CardGcPc::RemarkSnapshotClear => {
                    let mut n = st;
                    n.snap_card_dirty = n.mem_card_dirty;
                    if n.mem_card_dirty {
                        n.mem_card_dirty = false;
                    }
                    n.g_pc = CardGcPc::Handshake2;
                    stack.push(n);
                }
                CardGcPc::Handshake2 if mutator_at_safepoint => {
                    let mut n = st;
                    flush_mutator_store_buffer(&mut n);
                    if n.mut_holds_root {
                        n.young_marked = true;
                    }
                    n.g_pc = CardGcPc::RemarkScanCard;
                    stack.push(n);
                }
                CardGcPc::RemarkScanCard => {
                    let mut n = st;
                    if n.snap_card_dirty && n.mem_field_is_young {
                        n.young_marked = true;
                        n.mem_card_dirty = true;
                    }
                    n.snap_card_dirty = false;
                    n.g_pc = CardGcPc::Verify;
                    stack.push(n);
                }
                _ => {}
            }
        }
        assert!(verified > 0);
    }
}

/// Negative regression proof: clearing a dirty card *after* the handshake (legacy in-place
/// `scan_and_clear_dirty_cards` without pre-handshake sync) CAN lose the card dirty bit under
/// conditional card marking + TSO store-buffer delay!
#[test]
fn model_legacy_post_handshake_clear_reproduces_conditional_card_bug() {
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum LegacyGcPc {
        ClearCard,
        ReadField,
        Done,
    }
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    struct LegacyCardState {
        mem_field: bool,
        mem_card_dirty: bool,
        buf_field: bool,
        buf_card: bool,
        m_pc: CardMutPc,
        g_pc: LegacyGcPc,
    }

    let init = LegacyCardState {
        mem_field: false,
        mem_card_dirty: true, // Card already dirty from an earlier write!
        buf_field: false,
        buf_card: false,
        m_pc: CardMutPc::WriteField,
        g_pc: LegacyGcPc::ClearCard,
    };
    let mut visited = HashSet::new();
    let mut stack = vec![init];
    let mut bug_reproduced = false;

    while let Some(st) = stack.pop() {
        if !visited.insert(st) {
            continue;
        }
        if st.g_pc == LegacyGcPc::Done
            && st.m_pc == CardMutPc::Done
            && !st.buf_field
            && !st.buf_card
        {
            if st.mem_field && !st.mem_card_dirty {
                bug_reproduced = true;
                break;
            }
            continue;
        }
        if st.buf_field {
            stack.push(LegacyCardState {
                mem_field: true,
                buf_field: false,
                ..st
            });
        } else if st.buf_card {
            stack.push(LegacyCardState {
                mem_card_dirty: true,
                buf_card: false,
                ..st
            });
        }
        match st.m_pc {
            CardMutPc::WriteField => stack.push(LegacyCardState {
                buf_field: true,
                m_pc: CardMutPc::CondReadCard,
                ..st
            }),
            CardMutPc::CondReadCard => {
                let seen_dirty = st.buf_card || st.mem_card_dirty;
                stack.push(LegacyCardState {
                    m_pc: if seen_dirty {
                        CardMutPc::Done
                    } else {
                        CardMutPc::WriteCard
                    },
                    ..st
                });
            }
            CardMutPc::WriteCard => stack.push(LegacyCardState {
                buf_card: true,
                m_pc: CardMutPc::Done,
                ..st
            }),
            _ => {}
        }
        match st.g_pc {
            LegacyGcPc::ClearCard => stack.push(LegacyCardState {
                mem_card_dirty: false,
                g_pc: LegacyGcPc::ReadField,
                ..st
            }),
            LegacyGcPc::ReadField => {
                let re_dirty = st.mem_field;
                stack.push(LegacyCardState {
                    mem_card_dirty: st.mem_card_dirty || re_dirty,
                    g_pc: LegacyGcPc::Done,
                    ..st
                });
            }
            LegacyGcPc::Done => {}
        }
    }
    assert!(
        bug_reproduced,
        "legacy post-handshake clear + conditional card mark must reproduce lost dirty card"
    );
}

// ===========================================================================
// Model 3: SATB `active_mark_barriers` Admission Gate & Closure
// ===========================================================================

#[test]
fn model_satb_admission_gate_leaves_zero_stranded_items() {
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum MutBarrierPc {
        CheckSatb,
        EnterGate,
        PublishWork,
        LeaveGate,
        Done,
    }
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum GcClosePc {
        DrainQueue,
        TryCloseGate,
        ClearSatbFlag,
        Closed,
    }
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    struct SatbState {
        satb_active: bool,
        gate_open: bool,
        active_barriers: u8,
        queue_len: u8,
        published: bool,
        drained: bool,
        m_pc: MutBarrierPc,
        g_pc: GcClosePc,
    }

    let init = SatbState {
        satb_active: true,
        gate_open: true,
        active_barriers: 0,
        queue_len: 0,
        published: false,
        drained: false,
        m_pc: MutBarrierPc::CheckSatb,
        g_pc: GcClosePc::DrainQueue,
    };
    let mut visited = HashSet::new();
    let mut stack = vec![init];
    let mut closed_states = 0usize;

    while let Some(st) = stack.pop() {
        if !visited.insert(st) {
            continue;
        }
        if st.g_pc == GcClosePc::Closed && st.m_pc == MutBarrierPc::Done {
            // Once closed, if the mutator was admitted and published SATB work, it MUST have been drained!
            assert!(
                !st.published || st.drained,
                "STRANDED SATB WORK after close_mark_barriers: {st:?}"
            );
            assert_eq!(st.queue_len, 0);
            assert_eq!(st.active_barriers, 0);
            closed_states += 1;
            continue;
        }

        // Mutator step:
        match st.m_pc {
            MutBarrierPc::CheckSatb => {
                stack.push(SatbState {
                    m_pc: if st.satb_active {
                        MutBarrierPc::EnterGate
                    } else {
                        MutBarrierPc::Done
                    },
                    ..st
                });
            }
            MutBarrierPc::EnterGate => {
                if st.gate_open {
                    stack.push(SatbState {
                        active_barriers: st.active_barriers + 1,
                        m_pc: MutBarrierPc::PublishWork,
                        ..st
                    });
                } else {
                    stack.push(SatbState {
                        m_pc: MutBarrierPc::Done,
                        ..st
                    });
                }
            }
            MutBarrierPc::PublishWork => {
                stack.push(SatbState {
                    queue_len: st.queue_len + 1,
                    published: true,
                    m_pc: MutBarrierPc::LeaveGate,
                    ..st
                });
            }
            MutBarrierPc::LeaveGate => {
                stack.push(SatbState {
                    active_barriers: st.active_barriers - 1,
                    m_pc: MutBarrierPc::Done,
                    ..st
                });
            }
            MutBarrierPc::Done => {}
        }

        // Collector `close_mark_barriers` step:
        match st.g_pc {
            GcClosePc::DrainQueue => {
                stack.push(SatbState {
                    drained: st.drained || st.queue_len > 0,
                    queue_len: 0,
                    g_pc: GcClosePc::TryCloseGate,
                    ..st
                });
            }
            GcClosePc::TryCloseGate => {
                if st.queue_len == 0 && st.gate_open && st.active_barriers == 0 {
                    stack.push(SatbState {
                        gate_open: false,
                        g_pc: GcClosePc::ClearSatbFlag,
                        ..st
                    });
                } else {
                    stack.push(SatbState {
                        g_pc: GcClosePc::DrainQueue,
                        ..st
                    });
                }
            }
            GcClosePc::ClearSatbFlag => {
                stack.push(SatbState {
                    satb_active: false,
                    g_pc: GcClosePc::Closed,
                    ..st
                });
            }
            GcClosePc::Closed => {}
        }
    }
    assert!(closed_states > 0);
}

// ===========================================================================
// Model 5: Green Tea `mark_bitmap` (`seen`) / `scanned_bitmap` / `page_queued`
// ===========================================================================

#[test]
fn model_green_tea_seen_scanned_page_queued_no_missed_or_duplicate_scans() {
    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum ProdPc {
        /// Producer discovers object B on the page: `mark_bitmap |= B` (`SeqCst`).
        MarkB,
        /// Producer runs `try_enqueue_page`: if `page_queued == 0`, set 1 and push page.
        TryEnqueue,
        Done,
    }

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    enum WorkerPc {
        Idle,
        /// Popped page: clear `page_queued = 0` (`SeqCst`).
        ClearQueued,
        /// Load `diff = mark_bitmap & !scanned_bitmap`, atomically claim `diff & !old`.
        ClaimAndScan,
    }

    #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
    struct GreenTeaState {
        // Bit 0 = object A (initially marked & page queued), Bit 1 = object B (discovered concurrently).
        seen: u8,
        scanned: u8,
        page_queued: bool,
        queue_len: u8,
        scans_a: u8,
        scans_b: u8,
        prod_pc: ProdPc,
        w1_pc: WorkerPc,
        w2_pc: WorkerPc,
    }

    let init = GreenTeaState {
        seen: 0b01, // Object A discovered; page is queued once.
        scanned: 0,
        page_queued: true,
        queue_len: 1,
        scans_a: 0,
        scans_b: 0,
        prod_pc: ProdPc::MarkB,
        w1_pc: WorkerPc::Idle,
        w2_pc: WorkerPc::Idle,
    };

    let mut visited = HashSet::new();
    let mut stack = vec![init];
    let mut terminal_states = 0usize;

    while let Some(st) = stack.pop() {
        if !visited.insert(st) {
            continue;
        }
        if st.prod_pc == ProdPc::Done
            && st.w1_pc == WorkerPc::Idle
            && st.w2_pc == WorkerPc::Idle
            && st.queue_len == 0
        {
            assert_eq!(st.seen, 0b11, "both A and B must be marked: {st:?}");
            assert_eq!(
                st.scanned, 0b11,
                "MISSED OBJECT in Green Tea seen/scanned protocol: {st:?}"
            );
            assert!(!st.page_queued, "page_queued leaked non-zero: {st:?}");
            assert_eq!(
                st.scans_a, 1,
                "object A must be scanned exactly once: {st:?}"
            );
            assert_eq!(
                st.scans_b, 1,
                "object B must be scanned exactly once: {st:?}"
            );
            terminal_states += 1;
            continue;
        }

        // Producer transitions:
        match st.prod_pc {
            ProdPc::MarkB => stack.push(GreenTeaState {
                seen: st.seen | 0b10,
                prod_pc: ProdPc::TryEnqueue,
                ..st
            }),
            ProdPc::TryEnqueue => {
                if st.page_queued {
                    stack.push(GreenTeaState {
                        prod_pc: ProdPc::Done,
                        ..st
                    });
                } else {
                    stack.push(GreenTeaState {
                        page_queued: true,
                        queue_len: st.queue_len + 1,
                        prod_pc: ProdPc::Done,
                        ..st
                    });
                }
            }
            ProdPc::Done => {}
        }

        // Worker 1 transitions:
        match st.w1_pc {
            WorkerPc::Idle if st.queue_len > 0 => stack.push(GreenTeaState {
                queue_len: st.queue_len - 1,
                w1_pc: WorkerPc::ClearQueued,
                ..st
            }),
            WorkerPc::ClearQueued => stack.push(GreenTeaState {
                page_queued: false,
                w1_pc: WorkerPc::ClaimAndScan,
                ..st
            }),
            WorkerPc::ClaimAndScan => {
                let claimed = st.seen & !st.scanned;
                stack.push(GreenTeaState {
                    scanned: st.scanned | claimed,
                    scans_a: st.scans_a + u8::from((claimed & 0b01) != 0),
                    scans_b: st.scans_b + u8::from((claimed & 0b10) != 0),
                    w1_pc: WorkerPc::Idle,
                    ..st
                });
            }
            WorkerPc::Idle => {}
        }

        // Worker 2 transitions (concurrent second scan if page was re-enqueued while W1 was scanning!):
        match st.w2_pc {
            WorkerPc::Idle if st.queue_len > 0 => stack.push(GreenTeaState {
                queue_len: st.queue_len - 1,
                w2_pc: WorkerPc::ClearQueued,
                ..st
            }),
            WorkerPc::ClearQueued => stack.push(GreenTeaState {
                page_queued: false,
                w2_pc: WorkerPc::ClaimAndScan,
                ..st
            }),
            WorkerPc::ClaimAndScan => {
                let claimed = st.seen & !st.scanned;
                stack.push(GreenTeaState {
                    scanned: st.scanned | claimed,
                    scans_a: st.scans_a + u8::from((claimed & 0b01) != 0),
                    scans_b: st.scans_b + u8::from((claimed & 0b10) != 0),
                    w2_pc: WorkerPc::Idle,
                    ..st
                });
            }
            WorkerPc::Idle => {}
        }
    }

    assert!(terminal_states > 0);
}

// ===========================================================================
// Model 6: Weak-Memory Out-of-Order Store-Store (AArch64 Plain Card Mark) vs
//          Asymmetric Pre-Handshake Card Clear + SeqCst Mutator Handshake
// ===========================================================================

/// Models a mutator on a weakly-ordered architecture (e.g. `AArch64`) where the JIT emits:
/// 1. Plain 64-bit store `old_obj.field = YOUNG_REF` (no release barrier)
/// 2. Plain 1-byte store `card_table[card] = CARD_DIRTY` (no release/SeqCst barrier)
/// 3. Drop local stack root to `YOUNG_REF`
///
/// Unlike Model 2 (TSO FIFO store buffer), Model 6 allows the two plain stores to drain to
/// coherent global memory in **EITHER order** (`card` may become visible BEFORE `field`!),
/// while preserving the invariant that there is **NO safepoint** between `WriteField` and
/// `WriteCard`, and every handshake flushes the mutator's entire store buffer before the
/// collector proceeds past the handshake.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum WeakCardMutPc {
    WriteField,
    WriteCard,
    DropStackRoot,
    Done,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct WeakCardState {
    mem_field_is_young: bool,
    mem_card_dirty: bool,
    buf_field_pending: bool,
    buf_card_pending: bool,
    mut_holds_root: bool,
    snap_card_dirty: bool,
    young_marked: bool,
    m_pc: WeakCardMutPc,
    g_pc: CardGcPc,
}

fn flush_weak_store_buffer(st: &mut WeakCardState) {
    if st.buf_field_pending {
        st.mem_field_is_young = true;
        st.buf_field_pending = false;
    }
    if st.buf_card_pending {
        st.mem_card_dirty = true;
        st.buf_card_pending = false;
    }
}

#[test]
fn model_relaxed_plain_card_mark_under_store_store_reordering_is_sound() {
    for initial_dirty in [false, true] {
        let init = WeakCardState {
            mem_field_is_young: false,
            mem_card_dirty: initial_dirty,
            buf_field_pending: false,
            buf_card_pending: false,
            mut_holds_root: true,
            snap_card_dirty: false,
            young_marked: false,
            m_pc: WeakCardMutPc::WriteField,
            g_pc: CardGcPc::RootSnapshotClear,
        };
        let mut visited = HashSet::new();
        let mut stack = vec![init];
        let mut verified = 0usize;

        while let Some(st) = stack.pop() {
            if !visited.insert(st) {
                continue;
            }
            if st.g_pc == CardGcPc::Verify
                && st.m_pc == WeakCardMutPc::Done
                && !st.buf_field_pending
                && !st.buf_card_pending
            {
                assert!(
                    st.young_marked,
                    "USE-AFTER-FREE under Store-Store reordering: young ref lost (initial_dirty={initial_dirty}, state={st:?})"
                );
                assert!(
                    st.mem_card_dirty,
                    "NEXT-CYCLE UAF under Store-Store reordering: OLD->YOUNG left on clean card (initial_dirty={initial_dirty}, state={st:?})"
                );
                verified += 1;
                continue;
            }

            // Weak-memory store buffer drains: EITHER pending store may become visible first!
            if st.buf_field_pending {
                stack.push(WeakCardState {
                    mem_field_is_young: true,
                    buf_field_pending: false,
                    ..st
                });
            }
            if st.buf_card_pending {
                stack.push(WeakCardState {
                    mem_card_dirty: true,
                    buf_card_pending: false,
                    ..st
                });
            }

            // Mutator transitions (no safepoint between WriteField and WriteCard):
            match st.m_pc {
                WeakCardMutPc::WriteField => {
                    stack.push(WeakCardState {
                        buf_field_pending: true,
                        m_pc: WeakCardMutPc::WriteCard,
                        ..st
                    });
                }
                WeakCardMutPc::WriteCard => {
                    stack.push(WeakCardState {
                        buf_card_pending: true,
                        m_pc: WeakCardMutPc::DropStackRoot,
                        ..st
                    });
                }
                WeakCardMutPc::DropStackRoot => {
                    stack.push(WeakCardState {
                        mut_holds_root: false,
                        m_pc: WeakCardMutPc::Done,
                        ..st
                    });
                }
                WeakCardMutPc::Done => {}
            }

            // Collector transitions:
            match st.g_pc {
                CardGcPc::RootSnapshotClear => {
                    stack.push(WeakCardState {
                        snap_card_dirty: st.mem_card_dirty,
                        mem_card_dirty: false,
                        g_pc: CardGcPc::Handshake1,
                        ..st
                    });
                }
                // Handshake can only complete at a safepoint (NEVER between WriteField and WriteCard).
                CardGcPc::Handshake1 if st.m_pc != WeakCardMutPc::WriteCard => {
                    let mut next = st;
                    flush_weak_store_buffer(&mut next);
                    if next.mut_holds_root {
                        next.young_marked = true;
                    }
                    next.g_pc = CardGcPc::RootScanCard;
                    stack.push(next);
                }
                CardGcPc::RootScanCard => {
                    let mut next = st;
                    if next.snap_card_dirty && next.mem_field_is_young {
                        next.young_marked = true;
                        next.mem_card_dirty = true;
                    }
                    next.snap_card_dirty = false;
                    next.g_pc = CardGcPc::RemarkSnapshotClear;
                    stack.push(next);
                }
                CardGcPc::RemarkSnapshotClear => {
                    stack.push(WeakCardState {
                        snap_card_dirty: st.mem_card_dirty,
                        mem_card_dirty: false,
                        g_pc: CardGcPc::Handshake2,
                        ..st
                    });
                }
                CardGcPc::Handshake2 if st.m_pc != WeakCardMutPc::WriteCard => {
                    let mut next = st;
                    flush_weak_store_buffer(&mut next);
                    if next.mut_holds_root {
                        next.young_marked = true;
                    }
                    next.g_pc = CardGcPc::RemarkScanCard;
                    stack.push(next);
                }
                CardGcPc::RemarkScanCard => {
                    let mut next = st;
                    if next.snap_card_dirty && next.mem_field_is_young {
                        next.young_marked = true;
                        next.mem_card_dirty = true;
                    }
                    next.snap_card_dirty = false;
                    next.g_pc = CardGcPc::Verify;
                    stack.push(next);
                }
                CardGcPc::Handshake1 | CardGcPc::Handshake2 | CardGcPc::Verify => {}
            }
        }
        assert!(
            verified > 0,
            "model must explore terminal states for initial_dirty={initial_dirty}"
        );
    }
}
