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
use crate::intrinsic_methods::BoundIntrinsic;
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

/// Bit flags packed into [`CachedRegMethod::jit_flags`] for zero-string-scan Tier-0 JIT checks.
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
pub(crate) const JIT_FLAG_JDK: u8 = 1 << 0;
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
pub(crate) const JIT_FLAG_CLINIT: u8 = 1 << 1;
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
pub(crate) const JIT_FLAG_VECTOR_SUPPORT: u8 = 1 << 2;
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
pub(crate) const JIT_FLAG_STAY_INLINE: u8 = 1 << 3;

/// Cached lowered [`RegProgram`] together with its owning class, method, stack slot charge, and
/// resolved reference tables so in-loop Register-VM calls avoid `DashMap` lookups and redundant
/// `Arc<Class>`/`Arc<Method>` refcount traffic.
#[derive(Debug)]
pub(crate) struct CachedRegMethod {
    pub(crate) class: Arc<Class>,
    pub(crate) method: Arc<Method>,
    pub(crate) stack_slots: usize,
    /// True when this method is `<init>` on a class declaring at least one `final` instance field
    /// and therefore requires a JLS §17.5 `Release` fence before normal return.
    pub(crate) freeze_final_fields: bool,
    /// Set when this cached entry is evicted by class redefinition or post-sweep class unloading so
    /// in-flight `execute_reg_batch` frames immediately bail out of cached IC/reference fast paths.
    pub(crate) invalidated: std::sync::atomic::AtomicBool,
    /// Precomputed batch-mode invocation threshold (`0` = eager SIMD, `u32::MAX` = never enqueue).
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
    pub(crate) jit_batch_threshold: u32,
    /// Packed `JIT_FLAG_*` bits avoiding per-call string prefix scans.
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
    pub(crate) jit_flags: u8,
    pub(crate) program: Arc<RegProgram>,
    pub(crate) method_refs: Arc<ClassReferences<MethodRefEntry>>,
    pub(crate) field_refs: Arc<ClassReferences<FieldRefEntry>>,
    pub(crate) alloc_refs: Arc<ClassReferences<AllocRefEntry>>,
    pub(crate) resolved_constants: OnceLock<Arc<ClassReferences<crate::vm::ResolvedConstantEntry>>>,
    /// Per-call-site monomorphic inline cache (`call_ics.len() == program.call_sites.len()`).
    pub(crate) call_ics: Box<[OnceLock<RegCallIcTarget>]>,
}

impl CachedRegMethod {
    #[inline]
    pub(crate) fn is_valid(&self) -> bool {
        !self.invalidated.load(std::sync::atomic::Ordering::Acquire)
            && !self.method_refs.is_invalidated()
            && !self.field_refs.is_invalidated()
            && !self.alloc_refs.is_invalidated()
            && self
                .resolved_constants
                .get()
                .is_none_or(|rc| !rc.is_invalidated())
    }
}

/// Monomorphic call-site inline cache entry for zero-hash, zero-`TypeTable` in-loop dispatch
/// inside `reg_vm`.
#[derive(Debug)]
pub(crate) struct RegCallIcTarget {
    /// Flat Immix `ObjectHeader::type_id` of the cached receiver class (`0` for `invokestatic`/`invokespecial`).
    pub(crate) receiver_type_id: u32,
    pub(crate) target_class: Arc<Class>,
    pub(crate) target_method: Arc<Method>,
    pub(crate) intrinsic: Option<BoundIntrinsic>,
    /// Pre-validated zero-refcount fast intrinsic fn when eligible for direct in-loop call
    /// (`!synchronized && !scoped && arg_len <= 8`).
    pub(crate) fast_intrinsic: Option<ristretto_types::FastIntrinsicMethod<crate::Thread>>,
    /// Pre-lowered callee when the target is an ordinary Java method eligible for in-loop push.
    pub(crate) callee: Option<Arc<CachedRegMethod>>,
    /// True when the resolved `invokespecial` target is `java/lang/Object.<init>()V`.
    pub(crate) is_object_init: bool,
}

/// Entry in [`RegVmCache`] retaining `class_ptr` even for negative (`None`) lowering entries so
/// class unloading can evict them cleanly and prevent ABA pointer reuse.
#[derive(Debug, Clone)]
struct RegCacheEntry {
    class_ptr: usize,
    cached: Option<Arc<CachedRegMethod>>,
}

/// Per-VM lazy cache mapping `Arc::as_ptr(&method) as usize` -> `RegCacheEntry`.
///
/// Unused methods are never lowered, keeping cold startup cost at zero. Invalidated cleanly on
/// JVMTI class redefinition and class unloading.
#[derive(Debug)]
pub(crate) struct RegVmCache {
    entries: DashMap<usize, RegCacheEntry, RandomState>,
    /// Monotonic `false -> true` latch set before inserting the first entry into `entries`.
    /// Never reset to `false`, avoiding lost-update races with concurrent `get_or_lower` during
    /// `on_classes_unloaded` / `invalidate_all` while keeping cold startup probes lock-free.
    has_entries: std::sync::atomic::AtomicBool,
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
            entries: DashMap::with_hasher_and_shard_amount(RandomState::new(), 16),
            has_entries: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Lock-free fast check returning `true` if `method` already has a lowered Register-VM entry.
    #[inline]
    #[must_use]
    pub(crate) fn contains_method(&self, method: &Arc<Method>) -> bool {
        if !self.has_entries.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let key = Arc::as_ptr(method) as usize;
        self.entries
            .get(&key)
            .is_some_and(|entry| entry.cached.is_some())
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
            let cached = entry.cached.as_ref()?;
            if cached.is_valid() {
                return Some(Arc::clone(cached));
            }
        }
        let class_file = method
            .class_file()
            .cloned()
            .unwrap_or_else(|| class.current_class_file());
        let lowered = lower::lower_method(&class_file, method);
        let stack_slots = crate::Frame::stack_slots_for(method).unwrap_or(0);
        let cached = lowered.map(|program| {
            let cf_opt = method.class_file();
            let method_refs = vm.method_ref_cache().for_class_file(class, cf_opt);
            let field_refs = vm.field_ref_cache().for_class_file(class, cf_opt);
            let alloc_refs = vm.alloc_ref_cache().for_class_file(class, cf_opt);
            let mut ics = Vec::with_capacity(program.call_sites.len());
            for _ in 0..program.call_sites.len() {
                ics.push(OnceLock::new());
            }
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
            let (jit_batch_threshold, jit_flags) = compute_jit_meta(class, method, &program);
            let freeze_final_fields = method.name() == ristretto_classfile::CONSTRUCTOR_NAME
                && class.has_final_instance_fields();
            Arc::new(CachedRegMethod {
                class: Arc::clone(class),
                method: Arc::clone(method),
                stack_slots,
                freeze_final_fields,
                invalidated: std::sync::atomic::AtomicBool::new(false),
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
                jit_batch_threshold,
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
                jit_flags,
                program,
                method_refs,
                field_refs,
                alloc_refs,
                resolved_constants: OnceLock::new(),
                call_ics: ics.into_boxed_slice(),
            })
        });
        if cached.is_some() {
            method.set_jit_gate_flag(Method::JIT_GATE_REG_VM);
        }
        self.has_entries
            .store(true, std::sync::atomic::Ordering::Release);
        self.entries.insert(
            key,
            RegCacheEntry {
                class_ptr: Arc::as_ptr(class) as usize,
                cached: cached.clone(),
            },
        );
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
        let Some(cached) = &entry.cached else {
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

    /// Evicts cached Register-VM entries referencing unloaded classes or `TypeTable` `type_id`s
    /// before those `type_id`s are unregistered and recycled.
    pub(crate) fn on_classes_unloaded(
        &self,
        unloaded_class_ptrs: &ahash::AHashSet<usize>,
        unloaded_type_ids: &ahash::AHashSet<u32>,
    ) {
        if (unloaded_class_ptrs.is_empty() && unloaded_type_ids.is_empty())
            || self.entries.is_empty()
        {
            return;
        }

        let mut newly_evicted = ahash::AHashSet::new();
        self.entries.retain(|_, entry| {
            let mut evict = unloaded_class_ptrs.contains(&entry.class_ptr);
            if let Some(cached) = &entry.cached {
                if !evict {
                    evict =
                        cached_references_unloaded(cached, unloaded_class_ptrs, unloaded_type_ids);
                }
                if evict {
                    for prof in &cached.program.profile.call_sites {
                        if prof.references_unloaded_type_ids(unloaded_type_ids) {
                            prof.reset();
                        }
                    }
                    cached
                        .invalidated
                        .store(true, std::sync::atomic::Ordering::Release);
                    cached.method.clear_jit_gate_flag(Method::JIT_GATE_REG_VM);
                    newly_evicted.insert(Arc::as_ptr(cached) as usize);
                }
            }
            !evict
        });

        // Fixed-point pass: evict any surviving caller whose monomorphic `call_ics` retains a
        // strong `callee: Arc<CachedRegMethod>` pointing to an evicted entry.
        while !newly_evicted.is_empty() {
            let mut next_evicted = ahash::AHashSet::new();
            self.entries.retain(|_, entry| {
                let Some(cached) = &entry.cached else {
                    return true;
                };
                let holds_evicted_callee =
                    cached.call_ics.iter().filter_map(OnceLock::get).any(|ic| {
                        ic.callee.as_ref().is_some_and(|callee| {
                            newly_evicted.contains(&(Arc::as_ptr(callee) as usize))
                        })
                    });
                if holds_evicted_callee {
                    cached
                        .invalidated
                        .store(true, std::sync::atomic::Ordering::Release);
                    cached.method.clear_jit_gate_flag(Method::JIT_GATE_REG_VM);
                    next_evicted.insert(Arc::as_ptr(cached) as usize);
                    false
                } else {
                    true
                }
            });
            newly_evicted = next_evicted;
        }
    }

    /// Invalidates all cached Register-VM programs and inline caches (called on class redefinition).
    pub(crate) fn invalidate_all(&self) {
        for entry in &self.entries {
            if let Some(cached) = &entry.cached {
                cached
                    .invalidated
                    .store(true, std::sync::atomic::Ordering::Release);
                cached.method.clear_jit_gate_flag(Method::JIT_GATE_REG_VM);
            }
        }
        self.entries.clear();
    }
}

fn cached_references_unloaded(
    cached: &CachedRegMethod,
    unloaded_class_ptrs: &ahash::AHashSet<usize>,
    unloaded_type_ids: &ahash::AHashSet<u32>,
) -> bool {
    if unloaded_class_ptrs.contains(&(Arc::as_ptr(&cached.class) as usize)) {
        return true;
    }
    if cached.method_refs.is_invalidated()
        || cached.field_refs.is_invalidated()
        || cached.alloc_refs.is_invalidated()
        || cached
            .resolved_constants
            .get()
            .is_some_and(|rc| rc.is_invalidated())
    {
        return true;
    }
    if cached.call_ics.iter().filter_map(OnceLock::get).any(|ic| {
        (ic.receiver_type_id != 0 && unloaded_type_ids.contains(&ic.receiver_type_id))
            || unloaded_class_ptrs.contains(&(Arc::as_ptr(&ic.target_class) as usize))
            || ic.callee.as_ref().is_some_and(|callee| {
                unloaded_class_ptrs.contains(&(Arc::as_ptr(&callee.class) as usize))
            })
    }) {
        return true;
    }
    cached
        .program
        .profile
        .call_sites
        .iter()
        .any(|prof| prof.references_unloaded_type_ids(unloaded_type_ids))
}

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
fn compute_jit_meta(class: &Class, method: &Method, program: &RegProgram) -> (u32, u8) {
    let cname = class.name();
    let is_vector_support = cname == "jdk/internal/vm/vector/VectorSupport";
    let is_jdk_class = crate::jit::is_jdk_class_name(cname);
    let is_clinit = method.name() == "<clinit>";
    let is_tiny_leaf =
        !program.has_loop && program.call_sites.is_empty() && program.ops.len() <= 24;
    let stay_inline = is_jdk_class && is_tiny_leaf;
    let mut flags = 0u8;
    if is_jdk_class {
        flags |= JIT_FLAG_JDK;
    }
    if is_clinit {
        flags |= JIT_FLAG_CLINIT;
    }
    if is_vector_support {
        flags |= JIT_FLAG_VECTOR_SUPPORT;
    }
    if stay_inline {
        flags |= JIT_FLAG_STAY_INLINE;
    }
    let threshold = if is_vector_support {
        0
    } else if is_clinit || (is_jdk_class && is_tiny_leaf) {
        u32::MAX
    } else if is_jdk_class {
        if program.has_loop { 64 } else { 512 }
    } else if program.has_loop {
        1
    } else {
        16
    };
    (threshold, flags)
}

/// Active frame entry on a thread's flat Register-VM call stack (`RegWindow`).
#[derive(Debug)]
pub(crate) struct RegFrameEntry {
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

    #[expect(
        clippy::too_many_lines,
        reason = "white-box test builds synthetic classes covering all RegVmCache::on_classes_unloaded eviction paths"
    )]
    #[tokio::test]
    async fn on_classes_unloaded_evicts_declaring_ic_callee_profile_and_negative_entries()
    -> crate::Result<()> {
        use super::{RegCallIcTarget, RegVmCache};
        use ahash::AHashSet;
        use std::sync::Arc;

        let (vm, _thread) = crate::test::thread().await?;
        let cache = RegVmCache::new();

        // Build classes: target (with a call site), mid (with a call site), caller (with a call
        // site), and neg (jsr/ret method that produces a negative None cache entry).
        let make_caller_class =
            |name: &str| -> crate::Result<(Arc<Class>, Arc<ristretto_classloader::Method>)> {
                let mut cp = ConstantPool::default();
                let this_cls = cp.add_class(name)?;
                let super_cls = cp.add_class("java/lang/Object")?;
                let mr = cp.add_method_ref(super_cls, "hashCode", "()I")?;
                let m_name = cp.add_utf8("run")?;
                let m_desc = cp.add_utf8("(Ljava/lang/Object;)I")?;
                let code_name = cp.add_utf8("Code")?;
                let cls = Class::from(
                    None,
                    ClassFile {
                        constant_pool: cp,
                        this_class: this_cls,
                        super_class: super_cls,
                        methods: vec![ristretto_classfile::Method {
                            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                            name_index: m_name,
                            descriptor_index: m_desc,
                            attributes: vec![Attribute::Code {
                                name_index: code_name,
                                max_stack: 2,
                                max_locals: 1,
                                code: vec![
                                    Instruction::Aload_0,
                                    Instruction::Invokevirtual(mr),
                                    Instruction::Ireturn,
                                ],
                                exception_table: Vec::new(),
                                attributes: Vec::new(),
                            }],
                        }],
                        ..Default::default()
                    },
                )?;
                let m = cls.try_get_method("run", "(Ljava/lang/Object;)I")?;
                Ok((cls, m))
            };

        let (decl_cls, decl_m) = make_caller_class("RegUnloadDecl")?;
        let (mid_cls, mid_m) = make_caller_class("RegUnloadMid")?;
        let (outer_cls, outer_m) = make_caller_class("RegUnloadOuter")?;
        let (prof_cls, prof_m) = make_caller_class("RegUnloadProf")?;
        let (survivor_cls, survivor_m) = make_caller_class("RegUnloadSurvivor")?;

        // Negative lowering entry (jsr/ret).
        let (neg_cls, neg_m) = {
            let mut cp = ConstantPool::default();
            let this_cls = cp.add_class("RegUnloadNeg")?;
            let m_name = cp.add_utf8("jsrMethod")?;
            let m_desc = cp.add_utf8("()V")?;
            let code_name = cp.add_utf8("Code")?;
            let cls = Class::from(
                None,
                ClassFile {
                    constant_pool: cp,
                    this_class: this_cls,
                    methods: vec![ristretto_classfile::Method {
                        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                        name_index: m_name,
                        descriptor_index: m_desc,
                        attributes: vec![Attribute::Code {
                            name_index: code_name,
                            max_stack: 2,
                            max_locals: 1,
                            code: vec![
                                Instruction::Jsr(4),
                                Instruction::Return,
                                Instruction::Astore_0,
                                Instruction::Ret(0),
                            ],
                            exception_table: Vec::new(),
                            attributes: Vec::new(),
                        }],
                    }],
                    ..Default::default()
                },
            )?;
            let m = cls.try_get_method("jsrMethod", "()V")?;
            (cls, m)
        };

        let decl_cached = cache
            .get_or_lower(&vm, &decl_cls, &decl_m)
            .expect("decl lowered");
        let mid_cached = cache
            .get_or_lower(&vm, &mid_cls, &mid_m)
            .expect("mid lowered");
        let outer_cached = cache
            .get_or_lower(&vm, &outer_cls, &outer_m)
            .expect("outer lowered");
        let prof_cached = cache
            .get_or_lower(&vm, &prof_cls, &prof_m)
            .expect("prof lowered");
        let _survivor_cached = cache
            .get_or_lower(&vm, &survivor_cls, &survivor_m)
            .expect("survivor lowered");
        assert!(cache.get_or_lower(&vm, &neg_cls, &neg_m).is_none());
        assert!(cache.entries.contains_key(&(Arc::as_ptr(&neg_m) as usize)));

        // Populate `mid`'s IC with unloaded `receiver_type_id = 777`, `outer`'s IC with transitive
        // `callee = Some(mid_cached)`, and `prof`'s CallSiteProfile with `type_id = 777`.
        let _ = mid_cached
            .call_ics
            .first()
            .expect("mid call_ic")
            .set(RegCallIcTarget {
                receiver_type_id: 777,
                target_class: Arc::clone(&survivor_cls),
                target_method: Arc::clone(&survivor_m),
                intrinsic: None,
                fast_intrinsic: None,
                callee: None,
                is_object_init: false,
            });
        let _ = outer_cached
            .call_ics
            .first()
            .expect("outer call_ic")
            .set(RegCallIcTarget {
                receiver_type_id: 0,
                target_class: Arc::clone(&mid_cls),
                target_method: Arc::clone(&mid_m),
                intrinsic: None,
                fast_intrinsic: None,
                callee: Some(Arc::clone(&mid_cached)),
                is_object_init: false,
            });
        prof_cached
            .program
            .profile
            .call_sites
            .first()
            .expect("prof call_site")
            .record_receiver(777);

        let unloaded_ptrs = AHashSet::from([
            Arc::as_ptr(&decl_cls) as usize,
            Arc::as_ptr(&neg_cls) as usize,
        ]);
        let unloaded_tids = AHashSet::from([777u32]);
        cache.on_classes_unloaded(&unloaded_ptrs, &unloaded_tids);

        assert!(
            !cache.contains_method(&decl_m),
            "declaring class entry must be evicted"
        );
        assert!(
            !cache.entries.contains_key(&(Arc::as_ptr(&neg_m) as usize)),
            "negative cache entry for unloaded class must be evicted"
        );
        assert!(
            !cache.contains_method(&mid_m),
            "IC receiver_type_id entry must be evicted"
        );
        assert!(
            !cache.contains_method(&outer_m),
            "transitive ic.callee entry must be evicted"
        );
        assert!(
            !cache.contains_method(&prof_m),
            "CallSiteProfile type_id entry must be evicted"
        );
        assert_eq!(
            prof_cached
                .program
                .profile
                .call_sites
                .first()
                .expect("prof call_site")
                .type_id_0
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "evicted CallSiteProfile must be reset in place"
        );
        assert!(
            cache.contains_method(&survivor_m),
            "unrelated surviving entry must remain cached"
        );

        // Draining the last entry via `on_classes_unloaded` or `invalidate_all` must keep
        // `has_entries` monotonically latched to `true` and still evict subsequent inserts.
        cache.on_classes_unloaded(
            &AHashSet::from([Arc::as_ptr(&survivor_cls) as usize]),
            &AHashSet::new(),
        );
        assert!(cache.entries.is_empty());
        assert!(cache.has_entries.load(std::sync::atomic::Ordering::Acquire));

        let _relowered = cache
            .get_or_lower(&vm, &survivor_cls, &survivor_m)
            .expect("relowered");
        assert!(cache.contains_method(&survivor_m));
        cache.invalidate_all();
        assert!(cache.entries.is_empty());
        assert!(cache.has_entries.load(std::sync::atomic::Ordering::Acquire));
        let _relowered2 = cache
            .get_or_lower(&vm, &survivor_cls, &survivor_m)
            .expect("relowered after invalidate_all");
        assert!(cache.contains_method(&survivor_m));
        cache.on_classes_unloaded(
            &AHashSet::from([Arc::as_ptr(&survivor_cls) as usize]),
            &AHashSet::new(),
        );
        assert!(!cache.contains_method(&survivor_m));

        let _ = decl_cached;
        Ok(())
    }
}
