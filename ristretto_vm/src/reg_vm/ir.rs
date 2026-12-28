//! Compact 3-address register-based bytecode IR, sync-point tables, and Stage-4 profiling metadata.

use std::sync::atomic::{AtomicU32, Ordering};

/// Maximum register count (`max_locals + max_stack`) supported by the 8-bit register encoding.
pub(crate) const MAX_REGISTERS: usize = 248;

/// Kind of JVM method invocation lowered into [`RegOp::Invoke`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InvokeOpKind {
    Static,
    Special,
    Virtual,
    Interface,
}

/// Sub-int return narrowing required by JVMS §6.5.ireturn for `boolean`/`byte`/`char`/`short`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReturnNarrow {
    None,
    Boolean,
    Byte,
    Char,
    Short,
}

/// Compact 3-address register-based bytecode instruction.
///
/// Designed for dense instruction cache packing and jump-table dispatch in pure Rust (both native
/// `-Xint`/Tier-0 and `wasm32-wasip3`). Every branch target is a pre-resolved index into
/// [`RegProgram::ops`], and every constant-pool index (`cp`) indexes directly into the method's
/// constant pool and per-class resolution caches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegOp {
    // --- Moves & constants ---
    Mov {
        dst: u8,
        src: u8,
    },
    LoadI32 {
        dst: u8,
        val: i32,
    },
    LoadI64 {
        dst: u8,
        idx: u16,
    },
    LoadF32 {
        dst: u8,
        bits: u32,
    },
    LoadF64 {
        dst: u8,
        idx: u16,
    },
    LoadNull {
        dst: u8,
    },
    Ldc {
        dst: u8,
        cp: u16,
        wide: bool,
    },

    // --- 3-address integer ALU & fused constant/inc ops ---
    Iadd {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Isub {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Imul {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Idiv {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Irem {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Iand {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ior {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ixor {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ishl {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ishr {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Iushr {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ineg {
        dst: u8,
        src: u8,
    },
    IaddConst {
        dst: u8,
        src: u8,
        imm: i32,
    },
    IsubConst {
        dst: u8,
        src: u8,
        imm: i32,
    },
    Iinc {
        reg: u8,
        delta: i32,
    },

    // --- 3-address long ALU ---
    Ladd {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lsub {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lmul {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ldiv {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lrem {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Land {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lor {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lxor {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lshl {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lshr {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lushr {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Lneg {
        dst: u8,
        src: u8,
    },
    Lcmp {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },

    // --- 3-address float ALU ---
    Fadd {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Fsub {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Fmul {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Fdiv {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Frem {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Fneg {
        dst: u8,
        src: u8,
    },
    Fcmpl {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Fcmpg {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },

    // --- 3-address double ALU ---
    Dadd {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Dsub {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Dmul {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Ddiv {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Drem {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Dneg {
        dst: u8,
        src: u8,
    },
    Dcmpl {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },
    Dcmpg {
        dst: u8,
        lhs: u8,
        rhs: u8,
    },

    // --- Primitive conversions ---
    I2l {
        dst: u8,
        src: u8,
    },
    I2f {
        dst: u8,
        src: u8,
    },
    I2d {
        dst: u8,
        src: u8,
    },
    L2i {
        dst: u8,
        src: u8,
    },
    L2f {
        dst: u8,
        src: u8,
    },
    L2d {
        dst: u8,
        src: u8,
    },
    F2i {
        dst: u8,
        src: u8,
    },
    F2l {
        dst: u8,
        src: u8,
    },
    F2d {
        dst: u8,
        src: u8,
    },
    D2i {
        dst: u8,
        src: u8,
    },
    D2l {
        dst: u8,
        src: u8,
    },
    D2f {
        dst: u8,
        src: u8,
    },
    I2b {
        dst: u8,
        src: u8,
    },
    I2c {
        dst: u8,
        src: u8,
    },
    I2s {
        dst: u8,
        src: u8,
    },

    // --- Branches & fused loop superinstructions ---
    Goto {
        target: u32,
    },
    IfEq {
        src: u8,
        target: u32,
    },
    IfNe {
        src: u8,
        target: u32,
    },
    IfLt {
        src: u8,
        target: u32,
    },
    IfGe {
        src: u8,
        target: u32,
    },
    IfGt {
        src: u8,
        target: u32,
    },
    IfLe {
        src: u8,
        target: u32,
    },
    IfNull {
        src: u8,
        target: u32,
    },
    IfNonNull {
        src: u8,
        target: u32,
    },
    IfIcmpeq {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfIcmpne {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfIcmplt {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfIcmpge {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfIcmpgt {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfIcmple {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfAcmpeq {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfAcmpne {
        lhs: u8,
        rhs: u8,
        target: u32,
    },
    IfIcmpeqConst {
        lhs: u8,
        imm: i32,
        target: u32,
    },
    IfIcmpneConst {
        lhs: u8,
        imm: i32,
        target: u32,
    },
    IfIcmpltConst {
        lhs: u8,
        imm: i32,
        target: u32,
    },
    IfIcmpgeConst {
        lhs: u8,
        imm: i32,
        target: u32,
    },
    IfIcmpgtConst {
        lhs: u8,
        imm: i32,
        target: u32,
    },
    IfIcmpleConst {
        lhs: u8,
        imm: i32,
        target: u32,
    },
    IincIfIcmplt {
        reg: u8,
        delta: i16,
        rhs: u8,
        target: u32,
    },
    IincIfIcmple {
        reg: u8,
        delta: i16,
        rhs: u8,
        target: u32,
    },
    IincIfIcmpgt {
        reg: u8,
        delta: i16,
        rhs: u8,
        target: u32,
    },
    IincIfIcmpge {
        reg: u8,
        delta: i16,
        rhs: u8,
        target: u32,
    },
    IincIfIcmpne {
        reg: u8,
        delta: i16,
        rhs: u8,
        target: u32,
    },
    IincGoto {
        reg: u8,
        delta: i16,
        target: u32,
    },
    TableSwitch {
        src: u8,
        table_idx: u16,
    },
    LookupSwitch {
        src: u8,
        table_idx: u16,
    },

    // --- Direct flat arrays ---
    ArrayLength {
        dst: u8,
        arr: u8,
    },
    Baload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Caload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Saload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Iaload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Laload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Faload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Daload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Aaload {
        dst: u8,
        arr: u8,
        idx: u8,
    },
    Bastore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Castore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Sastore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Iastore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Lastore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Fastore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Dastore {
        arr: u8,
        idx: u8,
        val: u8,
    },
    Aastore {
        arr: u8,
        idx: u8,
        val: u8,
    },

    // --- Direct flat fields, allocations, and type checks ---
    GetField {
        dst: u8,
        obj: u8,
        cp: u16,
    },
    PutField {
        obj: u8,
        val: u8,
        cp: u16,
    },
    GetStatic {
        dst: u8,
        cp: u16,
    },
    PutStatic {
        val: u8,
        cp: u16,
    },
    New {
        dst: u8,
        cp: u16,
    },
    NewArray {
        dst: u8,
        count: u8,
        elem: u8,
    },
    ANewArray {
        dst: u8,
        count: u8,
        cp: u16,
    },
    CheckCast {
        obj: u8,
        cp: u16,
    },
    InstanceOf {
        dst: u8,
        obj: u8,
        cp: u16,
    },
    MonitorEnter {
        obj: u8,
    },
    MonitorExit {
        obj: u8,
    },

    // --- Calls, returns, and cold-opcode fallback ---
    Invoke {
        kind: InvokeOpKind,
        cp: u16,
        site: u16,
    },
    ReturnVoid,
    /// `ReturnVoid` for `<init>` on a class declaring at least one `final` instance field
    /// (emits a JLS §17.5 `Release` fence before returning without branching on ordinary returns).
    ReturnVoidFreeze,
    ReturnVal {
        src: u8,
        narrow: ReturnNarrow,
    },
    /// Fast-path in-loop 0-argument `invokedynamic` for cached frozen `ConstantCallSite`
    /// constants, falling back seamlessly to the canonical async handler when unlinked or dynamic.
    IndyConstFast {
        dst: u8,
        jvm_idx: u32,
    },
    /// Fast-path in-loop capturing `invokedynamic` for cached frozen `ConstantCallSite`s targeting
    /// trivial `DirectMethodHandle$Constructor` field initializers, falling back seamlessly to the
    /// canonical async handler when unlinked, non-trivial, or when TLAB allocation misses.
    IndyConstructFast {
        site: u16,
    },
    /// Delegates rare/async opcodes (`athrow`, `invokedynamic`, `multianewarray`, etc.) seamlessly
    /// to the canonical interpreter/async handler.
    Fallback {
        jvm_idx: u32,
    },
}

/// Pre-decoded `tableswitch` jump table with direct [`RegProgram::ops`] targets.
#[derive(Debug)]
pub(crate) struct RegTableSwitch {
    pub(crate) low: i32,
    pub(crate) high: i32,
    pub(crate) default_target: u32,
    pub(crate) targets: Box<[u32]>,
}

/// Pre-decoded `lookupswitch` jump table with sorted `(key, target_pc)` pairs.
#[derive(Debug)]
pub(crate) struct RegLookupSwitch {
    pub(crate) default_target: u32,
    pub(crate) pairs: Box<[(i32, u32)]>,
}

/// Expected JVM return value category at a [`RegCallSite`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegReturnKind {
    Void,
    Int,
    Long,
    Float,
    Double,
    Object,
}

impl RegReturnKind {
    #[inline]
    pub(crate) const fn from_opt_field_type(ft: Option<&ristretto_classfile::FieldType>) -> Self {
        match ft {
            None => Self::Void,
            Some(ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Long)) => {
                Self::Long
            }
            Some(ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Float)) => {
                Self::Float
            }
            Some(ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Double)) => {
                Self::Double
            }
            Some(ristretto_classfile::FieldType::Base(_)) => Self::Int,
            Some(
                ristretto_classfile::FieldType::Object(_)
                | ristretto_classfile::FieldType::Array(_),
            ) => Self::Object,
        }
    }

    #[inline]
    pub(crate) const fn matches_frame_value(self, fv: crate::local_variables::FrameValue) -> bool {
        matches!(
            (self, fv),
            (Self::Int, crate::local_variables::FrameValue::Int(_))
                | (Self::Long, crate::local_variables::FrameValue::Long(_))
                | (Self::Float, crate::local_variables::FrameValue::Float(_))
                | (Self::Double, crate::local_variables::FrameValue::Double(_))
                | (Self::Object, crate::local_variables::FrameValue::Object(_))
        )
    }
}

/// Per-call-site register metadata stored out-of-line from [`RegOp::Invoke`].
#[derive(Debug)]
pub(crate) struct RegCallSite {
    /// Start index in [`RegProgram::call_arg_regs`].
    pub(crate) arg_start: u32,
    /// Number of JVM arguments (including receiver for instance calls).
    pub(crate) arg_len: u16,
    /// Destination register for return value (`None` for `void` calls).
    pub(crate) dst: Option<u8>,
    /// JVM decoded instruction index of this invoke.
    pub(crate) jvm_idx: u32,
    /// Index into [`RegProfile::call_sites`].
    pub(crate) profile_idx: u16,
    /// True if this call site expects a return value pushed/stored.
    pub(crate) has_return: bool,
    /// Expected return category for polymorphic call-site validation.
    pub(crate) return_kind: RegReturnKind,
}

/// Per-`invokedynamic` capturing site metadata stored out-of-line from
/// [`RegOp::IndyConstructFast`].
#[derive(Debug)]
pub(crate) struct RegIndySite {
    /// Start index in [`RegProgram::call_arg_regs`].
    pub(crate) arg_start: u32,
    /// Number of JVM arguments captured by the `invokedynamic` call site.
    pub(crate) arg_len: u16,
    /// Destination register receiving the constructed object reference.
    pub(crate) dst: u8,
    /// JVM decoded instruction index of this `invokedynamic`.
    pub(crate) jvm_idx: u32,
    /// Raw JVM bytecode byte offset (`bci`) matching [`crate::call_site_cache::CallSiteKey`].
    pub(crate) bci: u32,
}

/// Source value for a live JVM operand-stack slot when materializing a Register-VM frame back to
/// a canonical [`crate::frame::FrameState`] at a cold async/fault/yield boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncSlot {
    Reg(u8),
    ConstI32(i32),
}

/// Snapshot descriptor for reconstructing the canonical JVM frame state before a `RegOp` executes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SyncEntry {
    /// Decoded JVM instruction index corresponding to this `RegOp`.
    pub(crate) jvm_idx: u32,
    /// Range into [`RegProgram::sync_slots`] holding the live JVM operand stack slots bottom-to-top.
    pub(crate) slot_start: u32,
    /// Number of live JVM operand stack slots before this `RegOp`.
    pub(crate) slot_len: u16,
}

/// Lock-free bimorphic receiver `type_id` profile for a single virtual/interface call site.
///
/// Populated during Tier-0 Register-VM execution and consumed by Stage-4 Tier-2 speculative
/// devirtualization and CHA-guarded inlining.
#[derive(Debug, Default)]
pub(crate) struct CallSiteProfile {
    pub(crate) type_id_0: AtomicU32,
    pub(crate) count_0: AtomicU32,
    pub(crate) type_id_1: AtomicU32,
    pub(crate) count_1: AtomicU32,
    pub(crate) overflow: AtomicU32,
}

impl CallSiteProfile {
    /// Record an observed non-zero Immix receiver `type_id` at this call site.
    ///
    /// Uses non-RMW saturated counts so steady-state virtual/interface calls avoid `LOCK XADD`
    /// serialization and cache-line dirtying in Tier-0 JIT mode.
    #[inline]
    pub(crate) fn record_receiver(&self, type_id: u32) {
        if type_id == 0 {
            return;
        }
        let t0 = self.type_id_0.load(Ordering::Relaxed);
        if t0 == type_id {
            let c0 = self.count_0.load(Ordering::Relaxed);
            if c0 < 16 {
                self.count_0.store(c0 + 1, Ordering::Relaxed);
            }
            return;
        }
        if t0 == 0
            && self
                .type_id_0
                .compare_exchange(0, type_id, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            self.count_0.store(1, Ordering::Relaxed);
            return;
        }
        let t1 = self.type_id_1.load(Ordering::Relaxed);
        if t1 == type_id {
            let c1 = self.count_1.load(Ordering::Relaxed);
            if c1 < 16 {
                self.count_1.store(c1 + 1, Ordering::Relaxed);
            }
            return;
        }
        if t1 == 0
            && self
                .type_id_1
                .compare_exchange(0, type_id, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            self.count_1.store(1, Ordering::Relaxed);
            return;
        }
        if self.overflow.load(Ordering::Relaxed) == 0 {
            self.overflow.store(1, Ordering::Relaxed);
        }
    }

    /// Returns `true` if either recorded receiver `type_id` belongs to `unloaded_type_ids`.
    #[inline]
    pub(crate) fn references_unloaded_type_ids(
        &self,
        unloaded_type_ids: &ahash::AHashSet<u32>,
    ) -> bool {
        let t0 = self.type_id_0.load(Ordering::Relaxed);
        if t0 != 0 && unloaded_type_ids.contains(&t0) {
            return true;
        }
        let t1 = self.type_id_1.load(Ordering::Relaxed);
        t1 != 0 && unloaded_type_ids.contains(&t1)
    }

    /// Clears recorded receiver `type_id`s so recycled `TypeTable` IDs cannot alias a previously
    /// unloaded class even if an in-flight `Arc<CachedRegMethod>` survives temporarily.
    #[inline]
    pub(crate) fn reset(&self) {
        self.type_id_0.store(0, Ordering::Relaxed);
        self.count_0.store(0, Ordering::Relaxed);
        self.type_id_1.store(0, Ordering::Relaxed);
        self.count_1.store(0, Ordering::Relaxed);
        self.overflow.store(0, Ordering::Relaxed);
    }
}

/// Packed `jit_state_epoch` state bits for lock-free Register-VM JIT dispatch checks.
pub(crate) const JIT_STATE_MISSING: u32 = 0;
pub(crate) const JIT_STATE_COMPILED: u32 = 1;
pub(crate) const JIT_STATE_REJECTED: u32 = 2;
pub(crate) const JIT_STATE_ENQUEUED: u32 = 3;

/// Per-method Tier-0 profiling counters stored inline on [`RegProgram`].
#[derive(Debug)]
pub(crate) struct RegProfile {
    pub(crate) invocations: AtomicU32,
    pub(crate) backedges: AtomicU32,
    /// Packed `(fast_cache_epoch_u30 << 2) | jit_state_u2` avoiding `DashMap` lookups on every
    /// in-loop Register-VM call while auto-invalidating whenever `Compiler::fast_cache` mutates.
    pub(crate) jit_state_epoch: AtomicU32,
    pub(crate) call_sites: Box<[CallSiteProfile]>,
}

impl RegProfile {
    pub(crate) fn new(call_site_count: usize) -> Self {
        let mut sites = Vec::with_capacity(call_site_count);
        for _ in 0..call_site_count {
            sites.push(CallSiteProfile::default());
        }
        Self {
            invocations: AtomicU32::new(0),
            backedges: AtomicU32::new(0),
            jit_state_epoch: AtomicU32::new(0),
            call_sites: sites.into_boxed_slice(),
        }
    }
}

/// Immutable lowered Register-VM bytecode program cached once per [`ristretto_classloader::Method`].
#[derive(Debug)]
pub(crate) struct RegProgram {
    pub(crate) ops: Box<[RegOp]>,
    /// Number of JVM local variable slots (`0..max_locals`).
    pub(crate) max_locals: u16,
    /// Total register window size (`max_locals + max_stack <= MAX_REGISTERS`).
    pub(crate) num_regs: u16,
    /// Exact JVM local slot index for each incoming parameter (including `this` for non-static).
    pub(crate) param_local_slots: Box<[u8]>,
    /// True if this method contains at least one backward branch (used for JIT tier-up checks).
    pub(crate) has_loop: bool,
    /// Out-of-line 64-bit integer constants referenced by [`RegOp::LoadI64`].
    pub(crate) const_i64: Box<[i64]>,
    /// Out-of-line 64-bit float constants referenced by [`RegOp::LoadF64`].
    pub(crate) const_f64: Box<[f64]>,
    /// Pre-decoded `tableswitch` jump tables.
    pub(crate) table_switches: Box<[RegTableSwitch]>,
    /// Pre-decoded `lookupswitch` jump tables.
    pub(crate) lookup_switches: Box<[RegLookupSwitch]>,
    /// Out-of-line invoke site metadata.
    pub(crate) call_sites: Box<[RegCallSite]>,
    /// Out-of-line capturing `invokedynamic` site metadata.
    pub(crate) indy_sites: Box<[RegIndySite]>,
    /// Flat array of argument register indices referenced by [`RegCallSite`] and [`RegIndySite`].
    pub(crate) call_arg_regs: Box<[u8]>,
    /// Per-`RegOp` sync-point descriptor (`sync_entries.len() == ops.len()`).
    pub(crate) sync_entries: Box<[SyncEntry]>,
    /// Flat array of [`SyncSlot`]s referenced by [`SyncEntry`].
    pub(crate) sync_slots: Box<[SyncSlot]>,
    /// Maps a canonical decoded JVM instruction index to its corresponding `RegOp` index,
    /// or `u32::MAX` if the instruction was fused into an earlier superinstruction.
    pub(crate) jvm_to_reg_pc: Box<[u32]>,
    /// Canonical operand-stack depth expected at each decoded JVM instruction index.
    pub(crate) jvm_entry_sp: Box<[u16]>,
    /// Sorted `(reg_pc, jvm_idx)` pairs for empty-stack backward-branch loop headers whose first
    /// lowered `RegOp` lives at `reg_pc` (preserving exact OSR entry points even when leading pure
    /// virtual loads/constants pushed onto the virtual stack before the first emitted `RegOp`).
    pub(crate) osr_headers: Box<[(u32, u32)]>,
    /// Lightweight per-method Tier-0 profiling counters.
    pub(crate) profile: RegProfile,
}

impl RegProgram {
    /// Returns the exact empty-stack JVM loop-header instruction index for `reg_pc` if `reg_pc` is
    /// a backward-branch target eligible for On-Stack Replacement (OSR).
    #[inline]
    #[must_use]
    pub(crate) fn osr_header_jvm_idx(&self, reg_pc: usize) -> Option<usize> {
        let key = u32::try_from(reg_pc).ok()?;
        let pos = self
            .osr_headers
            .binary_search_by_key(&key, |&(pc, _)| pc)
            .ok()?;
        self.osr_headers
            .get(pos)
            .map(|&(_, jvm_idx)| jvm_idx as usize)
    }

    /// Returns the `RegOp` program counter for resuming execution at decoded JVM instruction
    /// `jvm_idx`, if `jvm_idx` is a canonical entry boundary with matching stack depth.
    #[inline]
    #[must_use]
    pub(crate) fn entry_pc(&self, jvm_idx: usize, current_sp: usize) -> Option<usize> {
        let &reg_pc = self.jvm_to_reg_pc.get(jvm_idx)?;
        if reg_pc == u32::MAX {
            return None;
        }
        let &expected_sp = self.jvm_entry_sp.get(jvm_idx)?;
        (usize::from(expected_sp) == current_sp).then_some(reg_pc as usize)
    }

    /// Returns the decoded JVM instruction index corresponding to `reg_pc`.
    #[inline]
    #[must_use]
    pub(crate) fn jvm_idx_at(&self, reg_pc: usize) -> usize {
        self.sync_entries
            .get(reg_pc)
            .map_or(0, |entry| entry.jvm_idx as usize)
    }

    /// Returns the live JVM operand-stack slot sources immediately before `reg_pc`.
    #[inline]
    #[must_use]
    pub(crate) fn sync_slots_at(&self, reg_pc: usize) -> &[SyncSlot] {
        let Some(entry) = self.sync_entries.get(reg_pc) else {
            return &[];
        };
        let start = entry.slot_start as usize;
        let end = start + usize::from(entry.slot_len);
        self.sync_slots.get(start..end).unwrap_or(&[])
    }
}
