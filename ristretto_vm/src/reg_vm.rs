//! Pure-Rust Register-Based Bytecode VM (Stage 3: Tier-0 for Native `-Xint`, Startup/Warmup, and
//! `wasm32-wasip3` WASI).
//!
//! Lazily lowers verified JVM stack bytecode into compact 3-address [`ir::RegOp`] instructions with
//! virtual-stack copy elimination, destination forwarding, constant folding, fused loop
//! superinstructions, monomorphic call inline caches, and lightweight profiling counters for
//! Stage-4 Tier-2 speculative optimization and deoptimization.

#![forbid(unsafe_code)]

pub(crate) mod exec;
pub(crate) mod ir;
pub(crate) mod lower;

use crate::VM;
use crate::field_ref_cache::FieldRefEntry;
use crate::flat_fast::AllocRefEntry;
use crate::intrinsic_methods::IntrinsicMethod;
use crate::local_variables::FrameValue;
use crate::method_ref_cache::MethodRefEntry;
use crate::reference_cache::ClassReferences;
use ahash::RandomState;
use dashmap::DashMap;
pub(crate) use exec::{RegBatchOutcome, execute_reg_batch};
pub(crate) use ir::RegProgram;
use ristretto_classloader::{Class, Method};
use ristretto_gc::ObjectHeader;
use std::sync::{Arc, OnceLock};

/// Cached lowered [`RegProgram`] together with its owning class's resolved reference tables so
/// in-loop Register-VM calls avoid repeated `DashMap` lookups.
#[derive(Debug)]
pub(crate) struct CachedRegMethod {
    pub(crate) program: Arc<RegProgram>,
    pub(crate) method_refs: Arc<ClassReferences<MethodRefEntry>>,
    pub(crate) field_refs: Arc<ClassReferences<FieldRefEntry>>,
    pub(crate) alloc_refs: Arc<ClassReferences<AllocRefEntry>>,
    /// Per-call-site monomorphic inline cache (`call_ics.len() == program.call_sites.len()`).
    pub(crate) call_ics: Box<[OnceLock<RegCallIcTarget>]>,
}

/// Monomorphic call-site inline cache entry for zero-hash in-loop dispatch inside `reg_vm`.
#[derive(Debug)]
pub(crate) struct RegCallIcTarget {
    /// Raw `*const Class` pointer of the cached receiver class (`0` for `invokestatic`/`invokespecial`).
    pub(crate) receiver_class_ptr: usize,
    pub(crate) target_class: Arc<Class>,
    pub(crate) target_method: Arc<Method>,
    pub(crate) intrinsic: Option<IntrinsicMethod>,
    /// Pre-lowered callee when the target is an ordinary Java method eligible for in-loop push.
    pub(crate) callee: Option<Arc<CachedRegMethod>>,
}

/// Per-VM lazy cache mapping `Arc::as_ptr(&method) as usize` -> `Option<Arc<CachedRegMethod>>`.
///
/// Unused methods are never lowered, keeping cold startup cost at zero. Invalidated cleanly on
/// JVMTI class redefinition.
#[derive(Debug)]
pub(crate) struct RegVmCache {
    entries: DashMap<usize, Option<Arc<CachedRegMethod>>, RandomState>,
}

impl Default for RegVmCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RegVmCache {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            entries: DashMap::with_hasher(RandomState::new()),
        }
    }

    /// Returns the cached lowered [`CachedRegMethod`] for `(class, method)`, lowering lazily on
    /// first execution.
    pub(crate) fn get_or_lower(
        &self,
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
    ) -> Option<Arc<CachedRegMethod>> {
        let key = Arc::as_ptr(method) as usize;
        if let Some(entry) = self.entries.get(&key) {
            if let Some(cached) = entry.value()
                && !cached.method_refs.is_invalidated()
                && !cached.field_refs.is_invalidated()
                && !cached.alloc_refs.is_invalidated()
            {
                return Some(Arc::clone(cached));
            }
            if entry.value().is_none() {
                return None;
            }
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        let lowered = lower::lower_method(&class_file, method);
        let cached = lowered.map(|program| {
            let cf_opt = method.class_file();
            let method_refs = vm.method_ref_cache().for_class_file(class, cf_opt);
            let field_refs = vm.field_ref_cache().for_class_file(class, cf_opt);
            let alloc_refs = vm.alloc_ref_cache().for_class_file(class, cf_opt);
            let mut ics = Vec::with_capacity(program.call_sites.len());
            for _ in 0..program.call_sites.len() {
                ics.push(OnceLock::new());
            }
            Arc::new(CachedRegMethod {
                program,
                method_refs,
                field_refs,
                alloc_refs,
                call_ics: ics.into_boxed_slice(),
            })
        });
        self.entries.insert(key, cached.clone());
        cached
    }

    /// Returns observed concrete receiver Immix `type_id`s recorded at bytecode offset `bci`
    /// during Tier-0 Register-VM execution (used by Stage-4 Tier-2 speculative inlining).
    #[cfg(any(
        target_family = "wasm",
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    pub(crate) fn observed_call_receivers(&self, method: &Arc<Method>, bci: u32) -> Vec<u32> {
        let key = Arc::as_ptr(method) as usize;
        let Some(entry) = self.entries.get(&key) else {
            return Vec::new();
        };
        let Some(cached) = entry.value() else {
            return Vec::new();
        };
        let Some(jvm_idx) = method.instruction_index(bci as usize) else {
            return Vec::new();
        };
        let Some(site) = cached
            .program
            .call_sites
            .iter()
            .find(|s| s.jvm_idx as usize == jvm_idx)
        else {
            return Vec::new();
        };
        let Some(prof) = cached
            .program
            .profile
            .call_sites
            .get(usize::from(site.profile_idx))
        else {
            return Vec::new();
        };
        if prof.overflow.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(2);
        let t0 = prof.type_id_0.load(std::sync::atomic::Ordering::Relaxed);
        if t0 != 0 {
            out.push(t0);
        }
        let t1 = prof.type_id_1.load(std::sync::atomic::Ordering::Relaxed);
        if t1 != 0 && t1 != t0 {
            out.push(t1);
        }
        out
    }

    /// Invalidates all cached Register-VM programs and inline caches (called on class redefinition).
    pub(crate) fn invalidate_all(&self) {
        self.entries.clear();
    }
}

/// Active frame entry on a thread's flat Register-VM call stack (`RegWindow`).
#[derive(Debug)]
pub(crate) struct RegFrameEntry {
    pub(crate) class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    pub(crate) cached: Arc<CachedRegMethod>,
    pub(crate) reg_base: usize,
    /// Current `RegOp` PC (for non-top frames, points to the active `RegOp::Invoke`).
    pub(crate) pc: usize,
    /// Number of top operand-stack slots already consumed as arguments by the active nested callee.
    pub(crate) pending_call_args: u16,
    /// Destination register in the caller frame for this frame's return value (nested frames only).
    pub(crate) caller_ret_dst: Option<u8>,
    /// Whether the caller expects a return value pushed (nested frames only).
    pub(crate) has_return_type: bool,
    /// `JavaStack::used_slots` charge owned by this nested frame (`0` for root frame 0).
    pub(crate) slots: usize,
}

/// Reusable per-thread flat register window stored inside `JavaStack` and scanned by
/// `FrameRootScanner` for zero-STW GC root visibility.
#[derive(Debug, Default)]
pub(crate) struct RegWindow {
    pub(crate) regs: Vec<FrameValue>,
    pub(crate) frames: Vec<RegFrameEntry>,
}

impl RegWindow {
    /// Visits every live managed object reference currently residing in the flat register window.
    #[inline]
    pub(crate) fn visit_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        for &slot in &self.regs {
            if let FrameValue::Object(href) = slot
                && !href.is_null()
            {
                visitor(href.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ir::RegOp;
    use super::lower::lower_method;
    use ristretto_classfile::attributes::{Attribute, Instruction, LookupSwitch, TableSwitch};
    use ristretto_classfile::{ClassFile, ConstantPool, MethodAccessFlags};
    use ristretto_classloader::Class;

    fn build_method(
        descriptor: &str,
        max_stack: u16,
        max_locals: u16,
        code: Vec<Instruction>,
    ) -> (
        ClassFile<'static>,
        std::sync::Arc<ristretto_classloader::Method>,
    ) {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class("RegVmUnit").expect("add class");
        let name_index = constant_pool.add_utf8("test").expect("add name");
        let descriptor_index = constant_pool.add_utf8(descriptor).expect("add desc");
        let code_name_index = constant_pool.add_utf8("Code").expect("add Code");
        let method = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_name_index,
                max_stack,
                max_locals,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let class_file = ClassFile {
            constant_pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let class = Class::from(None, class_file.clone()).expect("build class");
        let loaded_method = class
            .try_get_method("test", descriptor)
            .expect("lookup method");
        (class_file, loaded_method)
    }

    #[test]
    fn lower_folds_iadd_const_and_forwards_store() {
        let (cf, method) = build_method(
            "(I)I",
            2,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Istore_1,
                Instruction::Iload_1,
                Instruction::Ireturn,
            ],
        );
        let prog = lower_method(&cf, &method).expect("lower succeeds");
        assert!(!prog.has_loop);
        assert!(matches!(
            prog.ops.first(),
            Some(RegOp::IaddConst {
                dst: 1,
                src: 0,
                imm: 1
            })
        ));
        assert!(matches!(
            prog.ops.get(1),
            Some(RegOp::ReturnVal { src: 1, .. })
        ));
        assert_eq!(prog.ops.len(), 2);
    }

    #[test]
    fn lower_fuses_counted_loop_and_const_compare() {
        // int sum = 0; for (int i = 0; i < n; i++) sum += i; return sum;
        // Byte offsets:
        // 0: iconst_0 (1)
        // 1: istore_1 (1)   // sum = 0
        // 2: iconst_0 (1)
        // 3: istore_2 (1)   // i = 0
        // 4: iload_2 (1)    // loop head
        // 5: iload_0 (1)    // n
        // 6: if_icmpge +13 -> 19 (3)
        // 9: iload_1 (1)
        // 10: iload_2 (1)
        // 11: iadd (1)
        // 12: istore_1 (1)
        // 13: iinc 2, 1 (3)
        // 16: goto -12 -> 4 (3)
        // 19: iload_1 (1)
        // 20: ireturn (1)
        let (cf, method) = build_method(
            "(I)I",
            2,
            3,
            vec![
                Instruction::Iconst_0,
                Instruction::Istore_1,
                Instruction::Iconst_0,
                Instruction::Istore_2,
                Instruction::Iload_2,
                Instruction::Iload_0,
                Instruction::If_icmpge(13),
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::Iadd,
                Instruction::Istore_1,
                Instruction::Iinc(2, 1),
                Instruction::Goto(-12),
                Instruction::Iload_1,
                Instruction::Ireturn,
            ],
        );
        let prog = lower_method(&cf, &method).expect("lower succeeds");
        assert!(prog.has_loop);
        assert!(
            prog.ops.iter().any(|op| matches!(
                op,
                RegOp::IincGoto {
                    reg: 2,
                    delta: 1,
                    ..
                }
            )),
            "expected fused IincGoto in {:?}",
            prog.ops
        );
    }

    #[test]
    fn lower_fuses_do_while_iinc_if_icmplt_and_const_branch() {
        // 0: iload_0 (1)
        // 1: bipush 10 (2)
        // 3: if_icmplt +6 -> 9 (3)
        // 6: iinc 0, 1 (3)
        // 9: iload_0 (1)
        // 10: iload_1 (1)
        // 11: if_icmplt -5 -> 6 (3)
        // 14: iload_0 (1)
        // 15: ireturn (1)
        let (cf, method) = build_method(
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Bipush(10),
                Instruction::If_icmplt(6),
                Instruction::Iinc(0, 1),
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::If_icmplt(-5),
                Instruction::Iload_0,
                Instruction::Ireturn,
            ],
        );
        let prog = lower_method(&cf, &method).expect("lower succeeds");
        assert!(prog.has_loop);
        assert!(
            prog.ops.iter().any(|op| matches!(
                op,
                RegOp::IfIcmpltConst {
                    lhs: 0,
                    imm: 10,
                    ..
                }
            )),
            "expected fused IfIcmpltConst in {:?}",
            prog.ops
        );
        // Because pc 9 is a branch target (leader), iinc at pc 6 cannot cross the leader into 9.
        // Test non-leader fusion directly:
        // 0: iinc 0, 1 (3)
        // 3: iload_0 (1)
        // 4: iload_1 (1)
        // 5: if_icmplt -5 -> 0 (3)
        // 8: iload_0 (1)
        // 9: ireturn (1)
        let (cf2, method2) = build_method(
            "(II)I",
            2,
            2,
            vec![
                Instruction::Iinc(0, 1),
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::If_icmplt(-5),
                Instruction::Iload_0,
                Instruction::Ireturn,
            ],
        );
        let prog2 = lower_method(&cf2, &method2).expect("lower succeeds");
        assert!(prog2.has_loop);
        assert!(
            prog2.ops.iter().any(|op| matches!(
                op,
                RegOp::IincIfIcmplt {
                    reg: 0,
                    delta: 1,
                    rhs: 1,
                    target: 0
                }
            )),
            "expected fused IincIfIcmplt in {:?}",
            prog2.ops
        );
    }

    #[test]
    fn lower_handles_dup_swap_switches_and_rejects_jsr() {
        let (cf_dup, m_dup) = build_method(
            "(II)I",
            4,
            2,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Swap,
                Instruction::Dup_x1,
                Instruction::Pop,
                Instruction::Isub,
                Instruction::Ireturn,
            ],
        );
        let prog_dup = lower_method(&cf_dup, &m_dup).expect("dup/swap lower succeeds");
        assert!(!prog_dup.ops.is_empty());

        // tableswitch at bci 1 (padding to 4-byte boundary -> len = 1 + 2 + 12 + 8 = 23 -> next bci 24)
        let (table_cf, table_method) = build_method(
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Tableswitch(Box::new(TableSwitch {
                    default: 25,
                    low: 0,
                    high: 1,
                    offsets: vec![23, 25],
                })),
                Instruction::Iconst_1,
                Instruction::Ireturn,
                Instruction::Iconst_2,
                Instruction::Ireturn,
            ],
        );
        let table_prog =
            lower_method(&table_cf, &table_method).expect("tableswitch lower succeeds");
        assert_eq!(table_prog.table_switches.len(), 1);

        let pairs = [(10, 27), (20, 29)].into_iter().collect();
        // lookupswitch at bci 1: 1 + 2 pad + 4 def + 4 npairs + 2*8 = 27 -> next bci 28
        let (lookup_cf, lookup_method) = build_method(
            "(I)I",
            2,
            1,
            vec![
                Instruction::Iload_0,
                Instruction::Lookupswitch(Box::new(LookupSwitch { default: 29, pairs })),
                Instruction::Iconst_1,
                Instruction::Ireturn,
                Instruction::Iconst_2,
                Instruction::Ireturn,
            ],
        );
        let lookup_prog =
            lower_method(&lookup_cf, &lookup_method).expect("lookupswitch lower succeeds");
        assert_eq!(lookup_prog.lookup_switches.len(), 1);

        let (cf_jsr, m_jsr) = build_method(
            "()V",
            2,
            1,
            vec![
                Instruction::Jsr(4),
                Instruction::Return,
                Instruction::Astore_0,
                Instruction::Ret(0),
            ],
        );
        assert!(
            lower_method(&cf_jsr, &m_jsr).is_none(),
            "jsr/ret must fall back to stack interpreter"
        );
    }
}
