use super::policy::{
    can_redefine_classes, is_daemon_blocking_method, is_jdk_class_name, is_stack_sensitive_method,
};
use super::{Compiler, cache_key, cha};
use crate::intrinsic_methods::MethodRegistry;
use crate::{Thread, VM};
use ristretto_classloader::{Class, Method};
use ristretto_gc::GarbageCollector;
use std::collections::VecDeque;
use std::sync::Arc;

/// Borrowed read-only VM subsystems needed during JIT inlining without holding an `Arc<VM>`.
#[derive(Clone, Copy)]
pub(super) struct InlineContext<'a> {
    pub(super) compiler: Option<&'a Compiler>,
    pub(super) gc: &'a GarbageCollector,
    pub(super) method_registry: &'a MethodRegistry,
    pub(super) reg_vm_cache: &'a crate::reg_vm::RegVmCache,
    pub(super) verify_mode: ristretto_classfile::VerifyMode,
    pub(super) finalization_enabled: bool,
    pub(super) can_redefine_classes: bool,
}

impl<'a> InlineContext<'a> {
    pub(super) fn from_vm(vm: &'a VM) -> Self {
        Self {
            compiler: vm.compiler(),
            gc: vm.garbage_collector(),
            method_registry: vm.method_registry(),
            reg_vm_cache: vm.reg_vm_cache(),
            verify_mode: vm.configuration().verify_mode(),
            finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
            can_redefine_classes: can_redefine_classes(vm),
        }
    }
}

struct SpeculativeTarget {
    expected_type_id: u32,
    declaring_owner: Arc<crate::fast_jit::CompiledClassOwner>,
    method: Arc<Method>,
}

pub(super) struct VmInlineProvider<'a> {
    pub(super) ctx: InlineContext<'a>,
    allow_inlining: bool,
    is_tier2: bool,
    is_mega_specialized: bool,
    mega_profile_threshold: Option<u32>,
    /// `cache_key` of the root method being compiled (recorded as CHA dependency owner).
    root_method_key: usize,
    /// Unique CHA compilation token for this compilation attempt (`ChaRegistry::begin_compile`).
    root_compile_id: u64,
    /// Pointer to the root `CompiledClassOwner` when compiling `<clinit>`, allowing the class
    /// initializer to fold writes to its own `static final` primitive fields while `BeingInitialized`.
    root_is_clinit_ptr: Option<usize>,
    pub(super) by_ptr: ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
    /// Profile-guided monomorphic/bimorphic/trimorphic (or Top-K partial megamorphic) concrete
    /// targets keyed by `(caller_owner_ptr, cp_index, bci)`.
    speculative_by_site: ahash::AHashMap<(usize, u16, usize), Vec<SpeculativeTarget>>,
    /// Profiled megamorphic virtual/interface call sites `(caller_owner_ptr, bci)` so Tier-2
    /// checks `CallIc::mega_ptr` on the very first branch.
    megamorphic_sites: ahash::AHashSet<(usize, usize)>,
    /// Subset of `megamorphic_sites` that also carry frequency-ordered Top-K guarded targets.
    partial_megamorphic_sites: ahash::AHashSet<(usize, usize)>,
}

fn register_inline_owner(
    owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    let ptr = Arc::as_ptr(owner) as usize;
    by_ptr.insert(ptr, owner.clone());
    by_name
        .entry(owner.class.name().to_owned())
        .or_insert_with(|| owner.clone());
    let mut current = owner.class.parent().ok().flatten();
    while let Some(cur) = current {
        if by_name.contains_key(cur.name()) {
            break;
        }
        let cur_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class_file: cur.current_class_file(),
            class: cur.clone(),
        });
        let cur_ptr = Arc::as_ptr(&cur_owner) as usize;
        by_name.insert(cur.name().to_owned(), cur_owner.clone());
        by_ptr.insert(cur_ptr, cur_owner);
        current = cur.parent().ok().flatten();
    }
}

fn same_class_loader(a: &Class, b: &Class) -> bool {
    match (a.class_loader(), b.class_loader()) {
        (Ok(None), Ok(None)) => true,
        (Ok(Some(la)), Ok(Some(lb))) => Arc::ptr_eq(&la, &lb),
        _ => false,
    }
}

fn register_inline_class(
    class: &Arc<Class>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    if by_name.contains_key(class.name()) {
        return;
    }
    let owner = Arc::new(crate::fast_jit::CompiledClassOwner {
        class_file: class.current_class_file(),
        class: class.clone(),
    });
    register_inline_owner(&owner, by_ptr, by_name);
}

/// Returns `true` if initializing `class` per JVMS §5.5 is guaranteed to execute zero `<clinit>`
/// bytecode and zero initialization side effects (no uninitialized superclass has `<clinit>`,
/// JFR event auto-registration, or `static final String` `ConstantValue` initialization; no
/// uninitialized superinterface has `<clinit>`; and no ancestor is currently initializing or
/// previously failed initialization).
fn has_trivial_init_chain(class: &Arc<Class>) -> bool {
    let mut visited_ifaces = ahash::AHashSet::default();
    let mut iface_stack: Vec<Arc<Class>> = Vec::new();
    let mut cur = Some(class.clone());
    while let Some(c) = cur {
        if matches!(c.is_initialized(), Ok(true)) {
            break;
        }
        if !matches!(
            c.initialization_state(),
            Ok(ristretto_classloader::InitializationState::NotInitialized)
        ) {
            return false;
        }
        if c.is_jfr_event_hierarchy()
            || c.method("<clinit>", "()V").is_some()
            || has_string_constant_static_field(&c)
        {
            return false;
        }
        if let Ok(ifaces) = c.interfaces() {
            iface_stack.extend(ifaces);
        }
        cur = c.parent().ok().flatten();
    }
    while let Some(iface) = iface_stack.pop() {
        let ptr = Arc::as_ptr(&iface) as usize;
        if !visited_ifaces.insert(ptr) {
            continue;
        }
        if matches!(iface.is_initialized(), Ok(true)) {
            continue;
        }
        if !matches!(
            iface.initialization_state(),
            Ok(ristretto_classloader::InitializationState::NotInitialized)
        ) {
            return false;
        }
        if iface.method("<clinit>", "()V").is_some() || has_string_constant_static_field(&iface) {
            return false;
        }
        if let Ok(parents) = iface.interfaces() {
            iface_stack.extend(parents);
        }
    }
    true
}

fn has_string_constant_static_field(class: &Class) -> bool {
    class.static_fields().iter().any(|field| {
        field.access_flags().contains(
            ristretto_classfile::FieldAccessFlags::STATIC
                | ristretto_classfile::FieldAccessFlags::FINAL,
        ) && matches!(
            field.field_type(),
            ristretto_classfile::FieldType::Object(name) if name == "java/lang/String"
        ) && field.attributes().iter().any(|attr| {
            matches!(
                attr,
                ristretto_classfile::attributes::Attribute::ConstantValue { .. }
            )
        })
    })
}

fn is_bootstrap_loader(class: &Class) -> bool {
    match class.class_loader() {
        Ok(None) => true,
        Ok(Some(loader)) => {
            loader.loader_type() == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
        }
        Err(_) => false,
    }
}

fn is_builtin_loader(class: &Class) -> bool {
    match class.class_loader() {
        Ok(None) => true,
        Ok(Some(loader)) => loader.loader_type().is_some() || loader.name() == "jar",
        Err(_) => false,
    }
}

fn compatible_inline_loader(caller: &Class, target: &Class) -> bool {
    same_class_loader(caller, target)
        || (is_builtin_loader(caller)
            && is_bootstrap_loader(target)
            && target.name().starts_with("java/"))
}

fn method_descriptor_is_bootstrap_only(method: &Method) -> bool {
    let check_ty = |ft: &ristretto_classfile::FieldType| -> bool {
        let mut cur = ft;
        while let ristretto_classfile::FieldType::Array(inner) = cur {
            cur = inner;
        }
        match cur {
            ristretto_classfile::FieldType::Object(name) => name.as_bytes().starts_with(b"java/"),
            ristretto_classfile::FieldType::Base(_) | ristretto_classfile::FieldType::Array(_) => {
                true
            }
        }
    };
    method.parameters().iter().all(check_ty) && method.return_type().is_none_or(check_ty)
}

/// Checks JVMS §5.4.4 accessibility of a resolved method before inlining.
///
/// For non-static cross-package `protected` methods, requires `referenced_class` (`T`) to be
/// assignable to `caller_class` (`D`) so verified receivers cannot violate JVMS §4.10.1.8;
/// superclass symbolic references (`D <: T`) defer to the VM slow path.
fn is_resolved_method_accessible_for_inline(
    caller_class: &Arc<Class>,
    referenced_class: &Arc<Class>,
    declaring: &Arc<Class>,
    method: &Arc<Method>,
) -> bool {
    if method.is_private() {
        return Arc::ptr_eq(caller_class, declaring);
    }
    if method.is_public()
        || caller_class
            .same_runtime_package(declaring)
            .unwrap_or(false)
    {
        return true;
    }
    method
        .access_flags()
        .contains(ristretto_classfile::MethodAccessFlags::PROTECTED)
        && cha::is_class_assignable_to(caller_class, declaring)
        && (method.is_static() || cha::is_class_assignable_to(referenced_class, caller_class))
}

fn can_inline_target_method(
    ctx: &InlineContext<'_>,
    caller_class: &Arc<Class>,
    declaring: &Arc<Class>,
    method: &Arc<Method>,
) -> bool {
    let same_loader = same_class_loader(caller_class, declaring);
    if !compatible_inline_loader(caller_class, declaring) {
        return false;
    }
    if !same_loader
        && (!method.is_public()
            || !method_descriptor_is_bootstrap_only(method)
            || declaring.module_name().ok().flatten().as_deref() != Some("java.base"))
    {
        return false;
    }
    if method.is_native()
        || method.is_abstract()
        || declaring.is_jfr_event_hierarchy()
        || (!declaring.is_verified()
            && Thread::should_verify_class_with_mode(ctx.verify_mode, declaring))
        || is_stack_sensitive_method(declaring, method)
        || is_daemon_blocking_method(declaring, method)
        || (method.is_static()
            && method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::SYNCHRONIZED))
        || method.code().iter().any(|ins| {
            matches!(
                ins,
                ristretto_classfile::attributes::Instruction::Monitorenter
                    | ristretto_classfile::attributes::Instruction::Monitorexit
            )
        })
    {
        return false;
    }
    !ctx.method_registry
        .has_any_entry(declaring.name(), method.name(), method.descriptor())
}

fn collect_observed_tids(
    ctx: &InlineContext<'_>,
    cur_method: &Arc<Method>,
    old_fn: Option<&ristretto_jit::fast::FastFunction>,
    _is_root: bool,
    bci: u32,
) -> Vec<u32> {
    let method_key = cache_key(cur_method);
    if ctx
        .compiler
        .is_some_and(|c| c.is_call_site_megamorphic(method_key, bci))
        || old_fn.is_some_and(|old| {
            old.ic_table()
                .is_call_site_megamorphic_for_method(method_key, bci)
        })
    {
        return Vec::new();
    }
    let mut tids: Vec<u32> = Vec::with_capacity(4);
    let mut push_unique = |tid: u32| {
        if tid != 0 && !tids.contains(&tid) {
            tids.push(tid);
        }
    };
    if let Some(c) = ctx.compiler {
        for tid in c.observed_call_receivers(method_key, bci) {
            push_unique(tid);
        }
    }
    if let Some(old) = old_fn {
        for tid in old
            .ic_table()
            .observed_call_receivers_for_method(method_key, bci)
        {
            push_unique(tid);
        }
    }
    for tid in ctx.reg_vm_cache.observed_call_receivers(cur_method, bci) {
        push_unique(tid);
    }
    tids
}

type ResolvedSpeculativeTargets = (Vec<(u32, Arc<Class>, Arc<Method>)>, usize);

fn resolve_speculative_tids(
    ctx: &InlineContext<'_>,
    cur_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    target_class: &Arc<Class>,
    resolved: &ristretto_classloader::ResolvedMethod,
    is_interface: bool,
    tids: &[u32],
) -> ResolvedSpeculativeTargets {
    let mut resolved_targets = Vec::with_capacity(tids.len());
    let mut distinct_methods = ahash::AHashSet::default();
    for &tid in tids {
        let Some(recv_cls) = cha::class_for_type_id(ctx.gc, tid) else {
            continue;
        };
        if !recv_cls.is_linked()
            || recv_cls.is_interface()
            || recv_cls.is_array()
            || recv_cls
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::ABSTRACT)
            || !cha::is_class_assignable_to(&recv_cls, target_class)
        {
            continue;
        }
        let Ok(selected) = recv_cls.select_concrete_method(resolved) else {
            continue;
        };
        if is_interface && !selected.method.is_public() {
            continue;
        }
        if !can_inline_target_method(
            ctx,
            &cur_owner.class,
            &selected.declaring_class,
            &selected.method,
        ) {
            continue;
        }
        distinct_methods.insert((
            Arc::as_ptr(&selected.declaring_class) as usize,
            cache_key(&selected.method),
        ));
        resolved_targets.push((tid, selected.declaring_class, selected.method));
    }
    (resolved_targets, distinct_methods.len())
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared CHA + profile-guided speculative target preload helper"
)]
#[expect(
    clippy::too_many_lines,
    reason = "handles CHA, grouped method-monomorphic/bimorphic, and Tier-3 partial-megamorphic resolution"
)]
fn preload_speculative_and_cha_targets(
    ctx: &InlineContext<'_>,
    root_method_key: usize,
    root_compile_id: u64,
    cur_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    cur_method: &Arc<Method>,
    old_fn: Option<&ristretto_jit::fast::FastFunction>,
    is_tier2: bool,
    allow_partial_mega: bool,
    depth: usize,
    max_depth: usize,
    max_methods: usize,
    bci: usize,
    cp_index: u16,
    is_interface: bool,
    target_class: &Arc<Class>,
    resolved: &ristretto_classloader::ResolvedMethod,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
    visited_methods: &mut ahash::AHashSet<usize>,
    worklist: &mut VecDeque<(Arc<crate::fast_jit::CompiledClassOwner>, Arc<Method>, usize)>,
    speculative_by_site: &mut ahash::AHashMap<(usize, u16, usize), Vec<SpeculativeTarget>>,
    megamorphic_sites: &mut ahash::AHashSet<(usize, usize)>,
    partial_megamorphic_sites: &mut ahash::AHashSet<(usize, usize)>,
    used_mega_profile: &mut bool,
) {
    // JVMS §5.4.4: verify accessibility on the resolved method before preloading or
    // devirtualizing overrides (e.g., a public override of an inaccessible protected base method).
    if !is_resolved_method_accessible_for_inline(
        &cur_owner.class,
        target_class,
        &resolved.declaring_class,
        &resolved.method,
    ) {
        return;
    }

    // 1. Preload CHA single-implementation concrete target (virtual or interface).
    if let Some(c) = ctx.compiler {
        let cha_target = if is_interface {
            c.cha_single_interface_target(target_class, resolved, root_method_key, root_compile_id)
        } else {
            c.cha_single_virtual_target(target_class, resolved, root_method_key, root_compile_id)
        };
        if let Some(cha_rm) = cha_target
            && compatible_inline_loader(&cur_owner.class, &cha_rm.declaring_class)
        {
            register_inline_class(&cha_rm.declaring_class, by_ptr, by_name);
            if depth < max_depth
                && visited_methods.len() < max_methods
                && visited_methods.insert(cache_key(&cha_rm.method))
                && let Some(decl_owner) = by_name.get(cha_rm.declaring_class.name()).cloned()
            {
                worklist.push_back((decl_owner, cha_rm.method, depth + 1));
            }
            return;
        }
    }

    if !is_tier2 {
        return;
    }

    let bci_u32 = u32::try_from(bci).unwrap_or(0);
    let cur_method_key = cache_key(cur_method);
    let site_is_mega = ctx
        .compiler
        .is_some_and(|c| c.is_call_site_megamorphic(cur_method_key, bci_u32))
        || old_fn.is_some_and(|old| {
            old.ic_table()
                .is_call_site_megamorphic_for_method(cur_method_key, bci_u32)
        });
    let (resolved_targets, is_partial_mega) = if site_is_mega {
        megamorphic_sites.insert((Arc::as_ptr(cur_owner) as usize, bci));
        if depth <= 4
            && let Some(old) = old_fn
        {
            let (hot_entries, total_hits) =
                old.ic_table()
                    .hot_megamorphic_targets_for_method(cur_method_key, bci_u32, 16);
            let min_total =
                u64::from(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD);
            // Fast path: if all observed receivers (5..=12 subclasses that overflowed the 4-entry
            // PIC) inherit the exact same 1 or 2 concrete methods (e.g. `ProtectedModeSegment`
            // subclasses sharing `Segment.getDoubleWord` / `translateAddressRead` / `checkAddress`),
            // promote them immediately at Tier-2 as a normal grouped inline instead of waiting for
            // Tier-3 or clamping child inline depth!
            let all_tids: Vec<u32> = hot_entries.iter().map(|&(tid, _)| tid).collect();
            let (grouped_targets, grouped_distinct) =
                if total_hits >= 16 && !all_tids.is_empty() && all_tids.len() <= 12 {
                    resolve_speculative_tids(
                        ctx,
                        cur_owner,
                        target_class,
                        resolved,
                        is_interface,
                        &all_tids,
                    )
                } else {
                    (Vec::new(), usize::MAX)
                };
            if !grouped_targets.is_empty()
                && grouped_targets.len() == all_tids.len()
                && grouped_distinct <= 2
            {
                if total_hits >= min_total {
                    *used_mega_profile = true;
                }
                (grouped_targets, false)
            } else if allow_partial_mega && total_hits >= min_total {
                // Mark the recompilation as megamorphic-specialized so Tier-3 drops dynamic
                // hit-count profiling overhead even on flat N-way sites where no receiver is
                // individually dominant.
                *used_mega_profile = true;
                // Select the top dominant receivers (>= 1.0% dynamic share each, up to 16 targets)
                // for O(1) hash `br_table` partial megamorphic inlining (Tier-3).
                let selected_tids: Vec<u32> = hot_entries
                    .into_iter()
                    .filter(|&(_, hits)| u64::from(hits).saturating_mul(100) >= total_hits)
                    .take(16)
                    .map(|(tid, _)| tid)
                    .collect();
                if selected_tids.is_empty() {
                    return;
                }
                let (sel_targets, sel_distinct) = resolve_speculative_tids(
                    ctx,
                    cur_owner,
                    target_class,
                    resolved,
                    is_interface,
                    &selected_tids,
                );
                if sel_targets.is_empty() {
                    return;
                }
                (sel_targets, sel_distinct > 2)
            } else {
                return;
            }
        } else {
            return;
        }
    } else {
        // 2. Otherwise collect profile-guided concrete receiver classes (up to 4 arbitrary targets,
        //    or up to 8 concrete subclasses when they collapse to <= 2 unique target methods).
        if depth > 4 {
            return;
        }
        let tids = collect_observed_tids(ctx, cur_method, old_fn, depth == 0, bci_u32);
        if tids.is_empty() {
            return;
        }
        let (sel_targets, sel_distinct) =
            resolve_speculative_tids(ctx, cur_owner, target_class, resolved, is_interface, &tids);
        if tids.len() > 4 && (sel_distinct == 0 || sel_distinct > 2) {
            megamorphic_sites.insert((Arc::as_ptr(cur_owner) as usize, bci));
            return;
        }
        if sel_targets.is_empty() {
            return;
        }
        (sel_targets, false)
    };
    let mut specs = Vec::with_capacity(resolved_targets.len());
    for (tid, declaring_class, method) in resolved_targets {
        register_inline_class(&declaring_class, by_ptr, by_name);
        let Some(decl_owner) = by_name.get(declaring_class.name()).cloned() else {
            continue;
        };
        if depth < max_depth
            && visited_methods.len() < max_methods
            && visited_methods.insert(cache_key(&method))
        {
            worklist.push_back((decl_owner.clone(), method.clone(), depth + 1));
        }
        specs.push(SpeculativeTarget {
            expected_type_id: tid,
            declaring_owner: decl_owner,
            method,
        });
    }
    if !specs.is_empty() {
        if is_partial_mega {
            partial_megamorphic_sites.insert((Arc::as_ptr(cur_owner) as usize, bci));
            *used_mega_profile = true;
        }
        speculative_by_site.insert((Arc::as_ptr(cur_owner) as usize, cp_index, bci), specs);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "inline provider preloads bounded bytecode call graphs with CHA, profile targets, and security/loader guards"
)]
pub(super) async fn preload_inline_provider<'a>(
    vm: &'a VM,
    thread: &Thread,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
    root_compile_id: u64,
) -> VmInlineProvider<'a> {
    let root_is_jdk = is_jdk_class_name(root_owner.class.name());
    let wasm_app_spec = cfg!(target_family = "wasm") && !root_is_jdk;
    let preload_max_depth: usize = if wasm_app_spec { 5 } else { 3 };
    let preload_max_methods: usize = if wasm_app_spec { 64 } else { 32 };

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    let mut speculative_by_site = ahash::AHashMap::default();
    let mut megamorphic_sites = ahash::AHashSet::default();
    let mut partial_megamorphic_sites = ahash::AHashSet::default();
    let mut used_mega_profile = false;
    register_inline_owner(root_owner, &mut by_ptr, &mut by_name);

    let root_is_builtin = is_builtin_loader(&root_owner.class);
    let allow_speculative_preload =
        !root_is_jdk && thread.active_security_manager().await.is_none() && root_is_builtin;
    let root_loader = root_owner.class.class_loader().ok().flatten();
    let ctx = InlineContext::from_vm(vm);

    if root_is_builtin {
        let mut visited_methods = ahash::AHashSet::default();
        visited_methods.insert(cache_key(root_method));
        let mut worklist = VecDeque::from([(root_owner.clone(), root_method.clone(), 0usize)]);

        while let Some((cur_owner, cur_method, depth)) = worklist.pop_front() {
            if depth > preload_max_depth {
                continue;
            }
            let Some(instructions) = cur_method.definition().attributes.iter().find_map(|attr| {
                if let ristretto_classfile::attributes::Attribute::Code { code, .. } = attr {
                    Some(code)
                } else {
                    None
                }
            }) else {
                continue;
            };
            let cp = &cur_owner.class_file.constant_pool;
            for (bci, ins) in
                ristretto_classfile::attributes::Instruction::with_offsets(instructions)
            {
                let (class_index, method_nat, invoke_cp, is_virtual, is_interface) = match ins {
                    ristretto_classfile::attributes::Instruction::Invokestatic(i)
                    | ristretto_classfile::attributes::Instruction::Invokespecial(i) => {
                        if let Some(ristretto_classfile::Constant::MethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index), *i, false, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Invokevirtual(i) => {
                        if let Some(ristretto_classfile::Constant::MethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index), *i, true, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Invokeinterface(i, _) => {
                        if let Some(ristretto_classfile::Constant::InterfaceMethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index), *i, false, true)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Getfield(i)
                    | ristretto_classfile::attributes::Instruction::Putfield(i)
                    | ristretto_classfile::attributes::Instruction::Getstatic(i)
                    | ristretto_classfile::attributes::Instruction::Putstatic(i) => {
                        if let Some(ristretto_classfile::Constant::FieldRef {
                            class_index, ..
                        }) = cp.get(*i)
                        {
                            (*class_index, None, 0, false, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::New(i) => {
                        (*i, None, 0, false, false)
                    }
                    _ => continue,
                };
                let Ok(target_class_name) = cp.try_get_class(class_index) else {
                    continue;
                };
                let target_str = target_class_name.to_str_lossy();
                if target_str.starts_with('[') {
                    continue;
                }
                let target_class = if let Some(existing) = by_name.get(target_str.as_ref()) {
                    existing.class.clone()
                } else if let Some(loader) = cur_owner
                    .class
                    .class_loader()
                    .ok()
                    .flatten()
                    .or_else(|| root_loader.clone())
                    && let Some(loaded) = loader.find_loaded(target_class_name).await
                    && compatible_inline_loader(&cur_owner.class, &loaded)
                {
                    register_inline_class(&loaded, &mut by_ptr, &mut by_name);
                    loaded
                } else if allow_speculative_preload
                    && !is_jdk_class_name(&target_str)
                    && let Ok(loaded) = thread
                        .load_referenced_class(&cur_owner.class, target_class_name)
                        .await
                    && same_class_loader(&root_owner.class, &loaded)
                {
                    register_inline_class(&loaded, &mut by_ptr, &mut by_name);
                    loaded
                } else {
                    continue;
                };
                if let Some(name_and_type_index) = method_nat
                    && let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(name_and_type_index)
                    && let (Ok(mname), Ok(mdesc)) =
                        (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
                {
                    let resolved = if is_interface {
                        target_class
                            .resolve_interface_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                    } else {
                        target_class.resolve_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                    };
                    let Ok(resolved) = resolved else {
                        continue;
                    };
                    if is_virtual || is_interface {
                        preload_speculative_and_cha_targets(
                            &ctx,
                            cache_key(root_method),
                            root_compile_id,
                            &cur_owner,
                            &cur_method,
                            None,
                            wasm_app_spec,
                            false,
                            depth,
                            preload_max_depth,
                            preload_max_methods,
                            bci,
                            invoke_cp,
                            is_interface,
                            &target_class,
                            &resolved,
                            &mut by_ptr,
                            &mut by_name,
                            &mut visited_methods,
                            &mut worklist,
                            &mut speculative_by_site,
                            &mut megamorphic_sites,
                            &mut partial_megamorphic_sites,
                            &mut used_mega_profile,
                        );
                    }
                    if !is_interface
                        && depth < preload_max_depth
                        && visited_methods.len() < preload_max_methods
                        && compatible_inline_loader(&cur_owner.class, &resolved.declaring_class)
                        && visited_methods.insert(cache_key(&resolved.method))
                    {
                        register_inline_class(&resolved.declaring_class, &mut by_ptr, &mut by_name);
                        if let Some(decl_owner) =
                            by_name.get(resolved.declaring_class.name()).cloned()
                        {
                            worklist.push_back((decl_owner, resolved.method, depth + 1));
                        }
                    }
                }
            }
        }
    }

    VmInlineProvider {
        ctx,
        allow_inlining: !ctx.can_redefine_classes,
        is_tier2: false,
        is_mega_specialized: false,
        mega_profile_threshold: Some(
            ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD,
        ),
        root_method_key: cache_key(root_method),
        root_compile_id,
        root_is_clinit_ptr: (root_method.name() == "<clinit>")
            .then_some(Arc::as_ptr(root_owner) as usize),
        by_ptr,
        by_name,
        speculative_by_site,
        megamorphic_sites,
        partial_megamorphic_sites,
    }
}

/// Megamorphic re-optimization phase for [`build_sync_inline_provider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MegaReoptMode {
    Normal,
    Reprofile,
    Final,
}

/// Builds a Tier-2 [`VmInlineProvider`] purely synchronously from `ChaRegistry`'s linked-class
/// table and accumulated PIC + Register-VM profiles (runs off the mutator thread with zero class
/// loading side effects).
#[expect(
    clippy::too_many_lines,
    reason = "synchronous Tier-2 inline graph preloader over already-linked CHA and profile targets"
)]
pub(super) fn build_sync_inline_provider<'a>(
    ctx: InlineContext<'a>,
    compiler: &'a Compiler,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
    old_fn: Option<&ristretto_jit::fast::FastFunction>,
    root_compile_id: u64,
    mega_mode: MegaReoptMode,
) -> VmInlineProvider<'a> {
    const PRELOAD_MAX_DEPTH: usize = 6;
    const PRELOAD_MAX_METHODS: usize = 192;

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    let mut speculative_by_site = ahash::AHashMap::default();
    let mut megamorphic_sites = ahash::AHashSet::default();
    let mut partial_megamorphic_sites = ahash::AHashSet::default();
    let mut used_mega_profile = false;
    register_inline_owner(root_owner, &mut by_ptr, &mut by_name);

    if is_builtin_loader(&root_owner.class) {
        let mut visited_methods = ahash::AHashSet::default();
        visited_methods.insert(cache_key(root_method));
        let mut worklist = VecDeque::from([(root_owner.clone(), root_method.clone(), 0usize)]);

        while let Some((cur_owner, cur_method, depth)) = worklist.pop_front() {
            if depth > PRELOAD_MAX_DEPTH {
                continue;
            }
            let Some(instructions) = cur_method.definition().attributes.iter().find_map(|attr| {
                if let ristretto_classfile::attributes::Attribute::Code { code, .. } = attr {
                    Some(code)
                } else {
                    None
                }
            }) else {
                continue;
            };
            let cp = &cur_owner.class_file.constant_pool;
            for (bci, ins) in
                ristretto_classfile::attributes::Instruction::with_offsets(instructions)
            {
                let (class_index, method_nat, invoke_cp, is_virtual, is_interface) = match ins {
                    ristretto_classfile::attributes::Instruction::Invokestatic(i)
                    | ristretto_classfile::attributes::Instruction::Invokespecial(i) => {
                        if let Some(ristretto_classfile::Constant::MethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index), *i, false, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Invokevirtual(i) => {
                        if let Some(ristretto_classfile::Constant::MethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index), *i, true, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Invokeinterface(i, _) => {
                        if let Some(ristretto_classfile::Constant::InterfaceMethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index), *i, false, true)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Getfield(i)
                    | ristretto_classfile::attributes::Instruction::Putfield(i)
                    | ristretto_classfile::attributes::Instruction::Getstatic(i)
                    | ristretto_classfile::attributes::Instruction::Putstatic(i) => {
                        if let Some(ristretto_classfile::Constant::FieldRef {
                            class_index, ..
                        }) = cp.get(*i)
                        {
                            (*class_index, None, 0, false, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::New(i) => {
                        (*i, None, 0, false, false)
                    }
                    _ => continue,
                };
                let Ok(target_class_name) = cp.try_get_class(class_index) else {
                    continue;
                };
                let target_str = target_class_name.to_str_lossy();
                if target_str.starts_with('[') {
                    continue;
                }
                let target_class = if let Some(existing) = by_name.get(target_str.as_ref()) {
                    existing.class.clone()
                } else {
                    let loaded_opt = {
                        let cha = compiler
                            .cha
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        cha.find_linked_class(target_str.as_ref(), |c| {
                            compatible_inline_loader(&cur_owner.class, c)
                        })
                    };
                    if let Some(loaded) = loaded_opt {
                        register_inline_class(&loaded, &mut by_ptr, &mut by_name);
                        loaded
                    } else {
                        continue;
                    }
                };
                if let Some(name_and_type_index) = method_nat
                    && let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(name_and_type_index)
                    && let (Ok(mname), Ok(mdesc)) =
                        (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
                {
                    let resolved = if is_interface {
                        target_class
                            .resolve_interface_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                    } else {
                        target_class.resolve_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                    };
                    let Ok(resolved) = resolved else {
                        continue;
                    };
                    if is_virtual || is_interface {
                        preload_speculative_and_cha_targets(
                            &ctx,
                            cache_key(root_method),
                            root_compile_id,
                            &cur_owner,
                            &cur_method,
                            old_fn,
                            true,
                            mega_mode != MegaReoptMode::Reprofile,
                            depth,
                            PRELOAD_MAX_DEPTH,
                            PRELOAD_MAX_METHODS,
                            bci,
                            invoke_cp,
                            is_interface,
                            &target_class,
                            &resolved,
                            &mut by_ptr,
                            &mut by_name,
                            &mut visited_methods,
                            &mut worklist,
                            &mut speculative_by_site,
                            &mut megamorphic_sites,
                            &mut partial_megamorphic_sites,
                            &mut used_mega_profile,
                        );
                    }
                    if !is_interface
                        && depth < PRELOAD_MAX_DEPTH
                        && visited_methods.len() < PRELOAD_MAX_METHODS
                        && compatible_inline_loader(&cur_owner.class, &resolved.declaring_class)
                        && visited_methods.insert(cache_key(&resolved.method))
                    {
                        register_inline_class(&resolved.declaring_class, &mut by_ptr, &mut by_name);
                        if let Some(decl_owner) =
                            by_name.get(resolved.declaring_class.name()).cloned()
                        {
                            worklist.push_back((decl_owner, resolved.method, depth + 1));
                        }
                    }
                }
            }
        }
    }

    let mega_profile_threshold = if mega_mode == MegaReoptMode::Reprofile {
        Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_REPROFILE_THRESHOLD)
    } else if used_mega_profile {
        if mega_mode == MegaReoptMode::Final {
            None
        } else {
            Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_RESPECIALIZE_THRESHOLD)
        }
    } else {
        Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD)
    };
    VmInlineProvider {
        ctx,
        allow_inlining: !ctx.can_redefine_classes,
        is_tier2: true,
        is_mega_specialized: used_mega_profile,
        mega_profile_threshold,
        root_method_key: cache_key(root_method),
        root_compile_id,
        root_is_clinit_ptr: (root_method.name() == "<clinit>")
            .then_some(Arc::as_ptr(root_owner) as usize),
        by_ptr,
        by_name,
        speculative_by_site,
        megamorphic_sites,
        partial_megamorphic_sites,
    }
}

impl ristretto_jit::fast::InlineProvider for VmInlineProvider<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "JVMS method resolution, CHA devirtualization, access validation, and dispatch gating kept inline together"
    )]
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
        f: &mut ristretto_jit::fast::InlineCalleeCallback<'_>,
    ) -> bool {
        if !self.allow_inlining {
            return false;
        }
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        let caller_class = &caller_owner.class;
        let cp = &caller_owner.class_file.constant_pool;
        let is_iface_call = invoke_kind == ristretto_jit::fast::FAST_INVOKE_INTERFACE;
        let (class_index, name_and_type_index) = match cp.get(cp_index) {
            Some(ristretto_classfile::Constant::MethodRef {
                class_index,
                name_and_type_index,
            }) if !is_iface_call => (*class_index, *name_and_type_index),
            Some(ristretto_classfile::Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            }) if is_iface_call => (*class_index, *name_and_type_index),
            _ => return false,
        };
        let Ok(target_class_name) = cp.try_get_class(class_index) else {
            return false;
        };
        let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(name_and_type_index) else {
            return false;
        };
        let (Ok(method_name), Ok(descriptor)) =
            (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
        else {
            return false;
        };
        let target_name_str = target_class_name.to_str_lossy();
        let Some(referenced_owner) = self.by_name.get(target_name_str.as_ref()) else {
            return false;
        };
        let referenced_class = &referenced_owner.class;
        if referenced_class.is_array()
            || (is_iface_call != referenced_class.is_interface())
            || !compatible_inline_loader(caller_class, referenced_class)
        {
            return false;
        }
        let same_package = caller_class
            .same_runtime_package(referenced_class)
            .unwrap_or(false);
        if !referenced_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC)
            && !same_package
        {
            return false;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = referenced_class.module_name().ok().flatten();
        if caller_mod.is_some() && target_mod.is_some() && caller_mod != target_mod {
            return false;
        }
        if !same_class_loader(caller_class, referenced_class)
            && target_mod.as_deref() != Some("java.base")
        {
            return false;
        }

        let method_name_str = method_name.to_str_lossy();
        let descriptor_str = descriptor.to_str_lossy();
        let resolved = if is_iface_call {
            referenced_class.resolve_interface_method(&method_name_str, &descriptor_str)
        } else {
            referenced_class.resolve_method(&method_name_str, &descriptor_str)
        };
        let Ok(resolved) = resolved else {
            return false;
        };
        if !is_resolved_method_accessible_for_inline(
            caller_class,
            referenced_class,
            &resolved.declaring_class,
            &resolved.method,
        ) {
            return false;
        }

        let (target, callee_kind) = match invoke_kind {
            ristretto_jit::fast::FAST_INVOKE_STATIC => {
                if !resolved.method.is_static() {
                    return false;
                }
                if !Arc::ptr_eq(&resolved.declaring_class, caller_class)
                    && !matches!(resolved.declaring_class.is_initialized(), Ok(true))
                {
                    return false;
                }
                (resolved, ristretto_jit::fast::InlineCalleeKind::Direct)
            }
            ristretto_jit::fast::FAST_INVOKE_SPECIAL => {
                if resolved.method.is_static() {
                    return false;
                }
                let Ok(selected) = referenced_class.select_special_method(caller_class, &resolved)
                else {
                    return false;
                };
                (selected, ristretto_jit::fast::InlineCalleeKind::Direct)
            }
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL => {
                if resolved.method.is_static() {
                    return false;
                }
                let class_is_final = referenced_class
                    .class_file()
                    .access_flags
                    .contains(ristretto_classfile::ClassAccessFlags::FINAL);
                let method_is_final = resolved
                    .method
                    .access_flags()
                    .contains(ristretto_classfile::MethodAccessFlags::FINAL);
                if class_is_final || method_is_final || resolved.method.is_private() {
                    (resolved, ristretto_jit::fast::InlineCalleeKind::Direct)
                } else if let Some(cha_target) = self.ctx.compiler.and_then(|c| {
                    c.cha_single_virtual_target(
                        referenced_class,
                        &resolved,
                        self.root_method_key,
                        self.root_compile_id,
                    )
                }) {
                    (
                        cha_target,
                        ristretto_jit::fast::InlineCalleeKind::ChaSpeculative,
                    )
                } else {
                    return false;
                }
            }
            ristretto_jit::fast::FAST_INVOKE_INTERFACE => {
                if resolved.method.is_static() {
                    return false;
                }
                let Some(cha_target) = self.ctx.compiler.and_then(|c| {
                    c.cha_single_interface_target(
                        referenced_class,
                        &resolved,
                        self.root_method_key,
                        self.root_compile_id,
                    )
                }) else {
                    return false;
                };
                if !cha_target.method.is_public() {
                    return false;
                }
                (
                    cha_target,
                    ristretto_jit::fast::InlineCalleeKind::ChaSpeculative,
                )
            }
            _ => return false,
        };

        let declaring = &target.declaring_class;
        let method = &target.method;
        if !can_inline_target_method(&self.ctx, caller_class, declaring, method) {
            return false;
        }

        let Some(declaring_owner) = self.by_name.get(declaring.name()) else {
            return false;
        };
        let declaring_ptr = Arc::as_ptr(declaring_owner) as usize;
        let method_ptr = Arc::as_ptr(method) as usize;
        let owner: Option<Arc<dyn std::any::Any + Send + Sync>> =
            Some(Arc::new((declaring_owner.clone(), method.clone())));
        f(
            &declaring_owner.class_file,
            method.definition(),
            declaring_ptr,
            method_ptr,
            callee_kind,
            owner,
        );
        true
    }

    fn with_speculative_callees(
        &self,
        caller_class_ptr: usize,
        _caller_scope_id: usize,
        bci: usize,
        invoke_kind: u32,
        cp_index: u16,
        f: &mut ristretto_jit::fast::SpeculativeCalleeCallback<'_>,
    ) -> usize {
        if !self.allow_inlining
            || !matches!(
                invoke_kind,
                ristretto_jit::fast::FAST_INVOKE_VIRTUAL
                    | ristretto_jit::fast::FAST_INVOKE_INTERFACE
            )
        {
            return 0;
        }
        let Some(targets) = self
            .speculative_by_site
            .get(&(caller_class_ptr, cp_index, bci))
        else {
            return 0;
        };
        let limit = 16usize;
        let mut count = 0usize;
        for spec in targets.iter().take(limit) {
            let declaring_ptr = Arc::as_ptr(&spec.declaring_owner) as usize;
            let method_ptr = Arc::as_ptr(&spec.method) as usize;
            let owner: Option<Arc<dyn std::any::Any + Send + Sync>> = Some(Arc::new((
                spec.declaring_owner.clone(),
                spec.method.clone(),
            )));
            f(
                spec.expected_type_id,
                &spec.declaring_owner.class_file,
                spec.method.definition(),
                declaring_ptr,
                method_ptr,
                owner,
            );
            count += 1;
        }
        count
    }

    fn is_tier2(&self) -> bool {
        self.is_tier2
    }

    fn is_mega_specialized(&self) -> bool {
        self.is_mega_specialized
    }

    fn mega_profile_threshold(&self) -> Option<u32> {
        self.mega_profile_threshold
    }

    fn is_partial_megamorphic_site(
        &self,
        caller_class_ptr: usize,
        _caller_scope_id: usize,
        bci: usize,
    ) -> bool {
        self.partial_megamorphic_sites
            .contains(&(caller_class_ptr, bci))
    }

    fn is_call_site_megamorphic(
        &self,
        caller_class_ptr: usize,
        _caller_scope_id: usize,
        bci: usize,
    ) -> bool {
        self.megamorphic_sites.contains(&(caller_class_ptr, bci))
    }

    fn is_direct_virtual_call(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
    ) -> bool {
        if invoke_kind != ristretto_jit::fast::FAST_INVOKE_VIRTUAL {
            return false;
        }
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        let caller_class = &caller_owner.class;
        let cp = &caller_owner.class_file.constant_pool;
        let Some(ristretto_classfile::Constant::MethodRef {
            class_index,
            name_and_type_index,
        }) = cp.get(cp_index)
        else {
            return false;
        };
        let Ok(target_class_name) = cp.try_get_class(*class_index) else {
            return false;
        };
        let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(*name_and_type_index) else {
            return false;
        };
        let (Ok(method_name), Ok(descriptor)) =
            (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
        else {
            return false;
        };
        let Some(referenced_owner) = self.by_name.get(target_class_name.to_str_lossy().as_ref())
        else {
            return false;
        };
        let referenced_class = &referenced_owner.class;
        if referenced_class.is_array() || referenced_class.is_interface() {
            return false;
        }
        let Ok(resolved) = referenced_class
            .resolve_method(&method_name.to_str_lossy(), &descriptor.to_str_lossy())
        else {
            return false;
        };
        if resolved.method.is_static()
            || !is_resolved_method_accessible_for_inline(
                caller_class,
                referenced_class,
                &resolved.declaring_class,
                &resolved.method,
            )
        {
            return false;
        }
        if referenced_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::FINAL)
            || resolved
                .method
                .access_flags()
                .contains(ristretto_classfile::MethodAccessFlags::FINAL)
            || resolved.method.is_private()
        {
            return true;
        }
        if self.ctx.can_redefine_classes {
            return false;
        }
        self.ctx
            .compiler
            .and_then(|c| {
                c.cha_single_virtual_target(
                    referenced_class,
                    &resolved,
                    self.root_method_key,
                    self.root_compile_id,
                )
            })
            .is_some()
    }

    fn is_object_init_noop(&self, caller_class_ptr: usize) -> bool {
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        self.ctx.compiler.is_some_and(|compiler| {
            compiler
                .can_elide_object_init_with_flag(self.ctx.finalization_enabled, &caller_owner.class)
        })
    }

    fn resolve_instance_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ristretto_jit::fast::ResolvedInstanceField> {
        let (declaring_class, field) = self.resolve_accessible_field(caller_class_ptr, cp_index)?;
        let flags = field.access_flags();
        if flags.contains(ristretto_classfile::FieldAccessFlags::STATIC) {
            return None;
        }
        let layout = declaring_class.instance_layout().ok()?;
        let slot = declaring_class.field_storage_slot(&field).ok()?;
        let (byte_offset, flat_kind) = declaring_class.field_byte_offset(slot).ok()?;
        if layout.referent_byte_offset == Some(byte_offset) {
            return None;
        }
        let in_arena = declaring_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::FINAL)
            && (layout.instance_size as usize) <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE;
        let declaring_ptr = self.owner_ptr_for_class(caller_class_ptr, &declaring_class);
        Some(ristretto_jit::fast::ResolvedInstanceField {
            byte_offset,
            field_kind: crate::fast_jit::flat_kind_to_fast(flat_kind),
            is_volatile: flags.contains(ristretto_classfile::FieldAccessFlags::VOLATILE),
            is_final: flags.contains(ristretto_classfile::FieldAccessFlags::FINAL),
            in_arena,
            declaring_class_ptr: declaring_ptr,
            owner: Some(declaring_class),
        })
    }

    fn resolve_static_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ristretto_jit::fast::ResolvedStaticField> {
        let (declaring_class, field) = self.resolve_accessible_field(caller_class_ptr, cp_index)?;
        let flags = field.access_flags();
        if !flags.contains(ristretto_classfile::FieldAccessFlags::STATIC) {
            return None;
        }
        let compiling_own_clinit = self.root_is_clinit_ptr == Some(caller_class_ptr)
            && self
                .by_ptr
                .get(&caller_class_ptr)
                .is_some_and(|caller_owner| Arc::ptr_eq(&caller_owner.class, &declaring_class));
        let init_ok = matches!(declaring_class.is_initialized(), Ok(true))
            || (compiling_own_clinit
                && !matches!(
                    declaring_class.initialization_state(),
                    Ok(ristretto_classloader::InitializationState::Failed { .. })
                ));
        if !init_ok {
            return None;
        }
        let slot = declaring_class.field_storage_slot(&field).ok()?;
        let storage = declaring_class.static_storage(slot).ok()?;
        let cell_ptr = storage.raw_cell_ptr() as usize;
        let is_volatile = flags.contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
        let is_final = flags.contains(ristretto_classfile::FieldAccessFlags::FINAL);
        let is_enum_const = flags.contains(ristretto_classfile::FieldAccessFlags::ENUM);
        let constant_bits = if is_final
            && !is_volatile
            && !compiling_own_clinit
            && matches!(declaring_class.is_initialized(), Ok(true))
        {
            if matches!(field.field_type(), ristretto_classfile::FieldType::Base(_)) {
                Some(storage.load_raw(false))
            } else if is_enum_const {
                // JLS §8.9 enum constants are immutable singleton objects on a non-moving GC heap,
                // rooted by `declaring_class` (retained in `ic_table` via `owner`).
                let raw = storage.load_raw(false);
                (raw != 0).then_some(raw)
            } else {
                None
            }
        } else {
            None
        };
        let declaring_ptr = self.owner_ptr_for_class(caller_class_ptr, &declaring_class);
        let owner: Arc<dyn std::any::Any + Send + Sync> = Arc::new((storage, declaring_class));
        Some(ristretto_jit::fast::ResolvedStaticField {
            cell_ptr,
            is_volatile,
            is_final,
            constant_bits,
            declaring_class_ptr: declaring_ptr,
            owner: Some(owner),
        })
    }

    fn resolve_alloc_size(&self, caller_class_ptr: usize, cp_index: u16) -> Option<u32> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let target_class_name = caller_owner
            .class_file
            .constant_pool
            .try_get_class(cp_index)
            .ok()?;
        let target = &self
            .by_name
            .get(target_class_name.to_str_lossy().as_ref())?
            .class;
        if !target.is_linked()
            || target.is_interface()
            || target.is_array()
            || target
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::ABSTRACT)
        {
            return None;
        }
        let layout = target.instance_layout().ok()?;
        if layout.reference_kind.is_some()
            || (layout.instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        {
            return None;
        }
        Some(layout.instance_size)
    }

    fn resolve_alloc_info(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ristretto_jit::fast::ResolvedAllocInfo> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let caller_class = &caller_owner.class;
        let target_class_name = caller_owner
            .class_file
            .constant_pool
            .try_get_class(cp_index)
            .ok()?;
        let target = &self
            .by_name
            .get(target_class_name.to_str_lossy().as_ref())?
            .class;
        if !target.is_linked()
            || target.is_interface()
            || target.is_array()
            || target
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::ABSTRACT)
            || !compatible_inline_loader(caller_class, target)
        {
            return None;
        }
        let same_pkg = caller_class.same_runtime_package(target).unwrap_or(false);
        if !target
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC)
            && !same_pkg
        {
            return None;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = target.module_name().ok().flatten();
        if caller_mod.is_some() && target_mod.is_some() && caller_mod != target_mod {
            return None;
        }
        let layout = target.instance_layout().ok()?;
        if (layout.instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let type_id = target.gc_type_id(self.ctx.gc).ok()?;
        let is_initialized =
            matches!(target.is_initialized(), Ok(true)) || has_trivial_init_chain(target);
        let is_finalizable = !target
            .resolve_method("finalize", "()V")
            .is_ok_and(|r| r.declaring_class.name() == "java/lang/Object");
        let is_reference_subclass = layout.reference_kind.is_some();
        let mut fields = Vec::with_capacity(layout.fields.len());
        for ((field, &byte_offset), &kind) in layout
            .fields
            .iter()
            .zip(layout.slot_offsets.iter())
            .zip(layout.slot_kinds.iter())
        {
            fields.push(ristretto_jit::fast::ResolvedFieldLayout {
                byte_offset,
                kind: crate::fast_jit::flat_kind_to_fast(kind),
                is_volatile: field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::VOLATILE),
            });
        }
        Some(ristretto_jit::fast::ResolvedAllocInfo {
            type_id,
            alloc_size: layout.instance_size,
            is_initialized,
            is_finalizable,
            is_reference_subclass,
            fields,
            owner: Some(target.clone()),
        })
    }
}

impl VmInlineProvider<'_> {
    /// Returns the `*const CompiledClassOwner` pointer identity corresponding to `declaring_class`
    /// so `FastCompiler`'s `emit.declaring_class_ptr == resolved.declaring_class_ptr` check
    /// compares matching pointer domains (`*const CompiledClassOwner` vs `*const CompiledClassOwner`).
    fn owner_ptr_for_class(&self, caller_class_ptr: usize, declaring_class: &Arc<Class>) -> usize {
        if let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr)
            && Arc::ptr_eq(&caller_owner.class, declaring_class)
        {
            return caller_class_ptr;
        }
        self.by_name
            .get(declaring_class.name())
            .filter(|owner| Arc::ptr_eq(&owner.class, declaring_class))
            .map_or(0, |owner| Arc::as_ptr(owner) as usize)
    }

    fn resolve_accessible_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<(Arc<Class>, Arc<ristretto_classloader::Field>)> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let caller_class = &caller_owner.class;
        let cp = &caller_owner.class_file.constant_pool;
        let (class_index, nat_index) = cp.try_get_field_ref(cp_index).ok()?;
        let target_class_name = cp.try_get_class(*class_index).ok()?;
        let (name_idx, desc_idx) = cp.try_get_name_and_type(*nat_index).ok()?;
        let name = cp.try_get_utf8(*name_idx).ok()?.to_str_lossy();
        let descriptor = cp.try_get_utf8(*desc_idx).ok()?.to_str_lossy();
        let field_type = ristretto_classfile::FieldType::parse(&descriptor).ok()?;
        let referenced_class = &self
            .by_name
            .get(target_class_name.to_str_lossy().as_ref())?
            .class;
        if referenced_class.is_array() {
            return None;
        }
        let same_pkg = caller_class.same_runtime_package(referenced_class).ok()?;
        if !referenced_class
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC)
            && !same_pkg
        {
            return None;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = referenced_class.module_name().ok().flatten();
        if caller_mod != target_mod {
            return None;
        }
        let (declaring_class, field) = referenced_class
            .resolve_field(&name, Some(&field_type))
            .ok()??;
        if !declaring_class.is_linked() {
            return None;
        }
        let flags = field.access_flags();
        let accessible = Arc::ptr_eq(caller_class, &declaring_class)
            || flags.contains(ristretto_classfile::FieldAccessFlags::PUBLIC)
            || (!flags.contains(ristretto_classfile::FieldAccessFlags::PRIVATE)
                && (caller_class
                    .same_runtime_package(&declaring_class)
                    .unwrap_or(false)
                    || (flags.contains(ristretto_classfile::FieldAccessFlags::PROTECTED)
                        && cha::is_class_assignable_to(caller_class, &declaring_class)
                        && (flags.contains(ristretto_classfile::FieldAccessFlags::STATIC)
                            || cha::is_class_assignable_to(referenced_class, caller_class)))));
        if !accessible {
            return None;
        }
        Some((declaring_class, field))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::Attribute;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags};

    fn build_class(
        name: &str,
        parent: Option<Arc<Class>>,
        with_string_const: bool,
    ) -> ristretto_classloader::Result<Arc<Class>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        let super_class = if let Some(p) = &parent {
            pool.add_class(p.name())?
        } else {
            0
        };
        let fields = if with_string_const {
            let fname = pool.add_utf8("LABEL")?;
            let fdesc = pool.add_utf8("Ljava/lang/String;")?;
            let attr_name = pool.add_utf8("ConstantValue")?;
            let str_idx = pool.add_string("hello")?;
            vec![Field {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: fname,
                descriptor_index: fdesc,
                field_type: ristretto_classfile::FieldType::Object(
                    "java/lang/String".to_owned().into(),
                ),
                attributes: vec![Attribute::ConstantValue {
                    name_index: attr_name,
                    constant_value_index: str_idx,
                }],
            }]
        } else {
            vec![]
        };
        let class = Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_21,
                access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
                constant_pool: pool,
                this_class,
                super_class,
                fields,
                ..Default::default()
            },
        )?;
        if let Some(p) = parent {
            class.set_parent(Some(p))?;
        }
        Ok(class)
    }

    #[test]
    fn has_trivial_init_chain_guards_jfr_string_constants_and_init_states()
    -> ristretto_classloader::Result<()> {
        let plain = build_class("test/Plain", None, false)?;
        assert!(has_trivial_init_chain(&plain));

        // Static final String with ConstantValue requires `initialize_string_constants`.
        let with_str = build_class("test/WithStringConst", None, true)?;
        assert!(!has_trivial_init_chain(&with_str));

        // JFR event hierarchy classes require `initialize_class` for auto-registration.
        let jfr_base = build_class("jdk/jfr/Event", None, false)?;
        assert!(jfr_base.is_jfr_event_hierarchy());
        assert!(!has_trivial_init_chain(&jfr_base));

        // BeingInitialized and Failed classes cannot bypass `initialize_class`.
        let initializing = build_class("test/Initializing", None, false)?;
        let _ = initializing.begin_initialization(1)?;
        assert!(!has_trivial_init_chain(&initializing));

        let failed = build_class("test/Failed", None, false)?;
        failed.fail_initialization("boom".to_owned())?;
        assert!(!has_trivial_init_chain(&failed));
        Ok(())
    }

    fn build_hierarchy_class<const NF: usize, const NM: usize>(
        name: &str,
        parent: Option<Arc<Class>>,
        fields_spec: &[(&str, FieldAccessFlags)],
        methods_spec: &[(&str, &str, ristretto_classfile::MethodAccessFlags)],
        extra_field_refs: &[(&str, &str, &str); NF],
        extra_method_refs: &[(&str, &str, &str); NM],
    ) -> ristretto_classloader::Result<(Arc<Class>, [u16; NF], [u16; NM])> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        let super_class = if let Some(p) = &parent {
            pool.add_class(p.name())?
        } else {
            0
        };
        let mut fields = Vec::with_capacity(fields_spec.len());
        for &(fname, flags) in fields_spec {
            let name_index = pool.add_utf8(fname)?;
            let descriptor_index = pool.add_utf8("I")?;
            fields.push(Field {
                access_flags: flags,
                name_index,
                descriptor_index,
                field_type: ristretto_classfile::FieldType::Base(
                    ristretto_classfile::BaseType::Int,
                ),
                attributes: vec![],
            });
        }
        let code_attr_name = pool.add_utf8("Code")?;
        let mut methods = Vec::with_capacity(methods_spec.len());
        for &(mname, mdesc, flags) in methods_spec {
            let name_index = pool.add_utf8(mname)?;
            let descriptor_index = pool.add_utf8(mdesc)?;
            let attributes = if flags.contains(ristretto_classfile::MethodAccessFlags::ABSTRACT) {
                vec![]
            } else {
                vec![Attribute::Code {
                    name_index: code_attr_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![
                        ristretto_classfile::attributes::Instruction::Iconst_1,
                        ristretto_classfile::attributes::Instruction::Ireturn,
                    ],
                    exception_table: vec![],
                    attributes: vec![],
                }]
            };
            methods.push(ristretto_classfile::Method {
                access_flags: flags,
                name_index,
                descriptor_index,
                attributes,
            });
        }
        let mut field_cp_indices = [0u16; NF];
        for (dst, &(owner, fname, fdesc)) in
            field_cp_indices.iter_mut().zip(extra_field_refs.iter())
        {
            let class_index = pool.add_class(owner)?;
            *dst = pool.add_field_ref(class_index, fname, fdesc)?;
        }
        let mut method_cp_indices = [0u16; NM];
        for (dst, &(owner, mname, mdesc)) in
            method_cp_indices.iter_mut().zip(extra_method_refs.iter())
        {
            let class_index = pool.add_class(owner)?;
            *dst = pool.add_method_ref(class_index, mname, mdesc)?;
        }
        let has_abstract = methods_spec
            .iter()
            .any(|(_, _, flags)| flags.contains(ristretto_classfile::MethodAccessFlags::ABSTRACT));
        let mut access_flags = ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER;
        if has_abstract {
            access_flags |= ClassAccessFlags::ABSTRACT;
        }
        let class = Class::from(
            None,
            ClassFile {
                version: ristretto_classfile::JAVA_21,
                access_flags,
                constant_pool: pool,
                this_class,
                super_class,
                fields,
                methods,
                ..Default::default()
            },
        )?;
        if let Some(p) = parent {
            class.set_parent(Some(p))?;
        }
        class.finalize_field_layout()?;
        let _ = class.begin_initialization(1)?;
        class.complete_initialization()?;
        Ok((class, field_cp_indices, method_cp_indices))
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises full JVMS 5.4.4 protected field folding and CHA/method inlining matrix"
    )]
    fn jvms_5_4_4_protected_field_and_method_inlining_rules() -> crate::Result<()> {
        use ristretto_classfile::MethodAccessFlags;
        use ristretto_jit::fast::InlineProvider;

        let (base, _, _) = build_hierarchy_class(
            "pkga/Base",
            None,
            &[
                ("protInst", FieldAccessFlags::PROTECTED),
                (
                    "protStat",
                    FieldAccessFlags::PROTECTED | FieldAccessFlags::STATIC,
                ),
            ],
            &[
                (
                    "protFinal",
                    "()I",
                    MethodAccessFlags::PROTECTED | MethodAccessFlags::FINAL,
                ),
                ("protVirtual", "()I", MethodAccessFlags::PROTECTED),
                ("protWidened", "()I", MethodAccessFlags::PROTECTED),
                (
                    "protStatic",
                    "()I",
                    MethodAccessFlags::PROTECTED | MethodAccessFlags::STATIC,
                ),
            ],
            &[],
            &[],
        )?;
        let (sub, sub_fields, sub_calls) = build_hierarchy_class(
            "pkgb/Sub",
            Some(base.clone()),
            &[],
            &[
                ("protVirtual", "()I", MethodAccessFlags::PROTECTED),
                ("protWidened", "()I", MethodAccessFlags::PUBLIC),
            ],
            &[
                ("pkgb/Sub", "protInst", "I"),
                ("pkgc/GrandSub", "protInst", "I"),
                ("pkga/Base", "protInst", "I"),
                ("pkgc/Sibling", "protInst", "I"),
                ("pkgb/SamePkgSibling", "protInst", "I"),
                ("pkga/Base", "protStat", "I"),
                ("pkgb/Sub", "protStat", "I"),
                ("pkgc/Sibling", "protStat", "I"),
            ],
            &[
                ("pkgb/Sub", "protFinal", "()I"),
                ("pkgc/GrandSub", "protFinal", "()I"),
                ("pkga/Base", "protFinal", "()I"),
                ("pkgc/Sibling", "protFinal", "()I"),
                ("pkgb/SamePkgSibling", "protFinal", "()I"),
                ("pkga/Base", "protStatic", "()I"),
                ("pkgb/Sub", "protStatic", "()I"),
                ("pkgc/Sibling", "protStatic", "()I"),
            ],
        )?;
        let (grand_sub, _, _) =
            build_hierarchy_class("pkgc/GrandSub", Some(sub.clone()), &[], &[], &[], &[])?;
        let (sibling, _, _) =
            build_hierarchy_class("pkgc/Sibling", Some(base.clone()), &[], &[], &[], &[])?;
        let (same_pkg_sibling, _, _) = build_hierarchy_class(
            "pkgb/SamePkgSibling",
            Some(base.clone()),
            &[],
            &[],
            &[],
            &[],
        )?;
        let (same_pkg, peer_fields, peer_calls) = build_hierarchy_class(
            "pkga/SamePkg",
            None,
            &[],
            &[],
            &[
                ("pkga/Base", "protInst", "I"),
                ("pkga/Base", "protStat", "I"),
            ],
            &[
                ("pkga/Base", "protFinal", "()I"),
                ("pkga/Base", "protStatic", "()I"),
            ],
        )?;
        let (unrelated, outsider_fields, outsider_calls) = build_hierarchy_class(
            "pkgc/Unrelated",
            None,
            &[],
            &[],
            &[
                ("pkga/Base", "protInst", "I"),
                ("pkga/Base", "protStat", "I"),
            ],
            &[
                ("pkga/Base", "protFinal", "()I"),
                ("pkga/Base", "protWidened", "()I"),
                ("pkga/Base", "protStatic", "()I"),
            ],
        )?;

        let gc = GarbageCollector::new();
        let method_registry = MethodRegistry::new(&ristretto_classfile::JAVA_21)?;
        let reg_vm_cache = crate::reg_vm::RegVmCache::default();
        let compiler = Compiler::new(false, false);
        if let Some(c) = &compiler {
            let mut cha = c
                .cha
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for cls in [
                &base,
                &sub,
                &grand_sub,
                &sibling,
                &same_pkg_sibling,
                &same_pkg,
                &unrelated,
            ] {
                cha.record_linked(cls);
            }
        }
        let mut by_ptr = ahash::AHashMap::default();
        let mut by_name = ahash::AHashMap::default();
        for cls in [
            &base,
            &sub,
            &grand_sub,
            &sibling,
            &same_pkg_sibling,
            &same_pkg,
            &unrelated,
        ] {
            register_inline_class(cls, &mut by_ptr, &mut by_name);
        }
        let sub_ptr = by_name
            .get("pkgb/Sub")
            .map_or(0, |o| Arc::as_ptr(o) as usize);
        let same_pkg_ptr = by_name
            .get("pkga/SamePkg")
            .map_or(0, |o| Arc::as_ptr(o) as usize);
        let unrel_ptr = by_name
            .get("pkgc/Unrelated")
            .map_or(0, |o| Arc::as_ptr(o) as usize);

        let provider = VmInlineProvider {
            ctx: InlineContext {
                compiler: compiler.as_ref(),
                gc: &gc,
                method_registry: &method_registry,
                reg_vm_cache: &reg_vm_cache,
                verify_mode: ristretto_classfile::VerifyMode::None,
                finalization_enabled: false,
                can_redefine_classes: false,
            },
            allow_inlining: true,
            is_tier2: true,
            root_method_key: 1,
            root_compile_id: 1,
            root_is_clinit_ptr: None,
            by_ptr,
            by_name,
            speculative_by_site: ahash::AHashMap::default(),
            megamorphic_sites: ahash::AHashSet::default(),
            partial_megamorphic_sites: ahash::AHashSet::default(),
            is_mega_specialized: false,
            mega_profile_threshold: None,
        };

        let [
            inst_via_sub,
            inst_via_grand,
            inst_via_base,
            inst_via_other_pkg_sib,
            inst_via_same_pkg_sib,
            stat_via_base,
            stat_via_sub,
            stat_via_sibling,
        ] = sub_fields;
        let [
            call_via_sub,
            call_via_grand,
            call_via_base,
            call_via_other_pkg_sib,
            call_via_same_pkg_sib,
            static_call_via_base,
            static_call_via_sub,
            static_call_via_sibling,
        ] = sub_calls;
        let [peer_inst_field, peer_static_field] = peer_fields;
        let [peer_final_call, peer_static_call] = peer_calls;
        let [outsider_inst_field, outsider_static_field] = outsider_fields;
        let [
            outsider_final_call,
            outsider_widened_call,
            outsider_static_call,
        ] = outsider_calls;

        // Cross-package subclass instance field folding: T <: D allowed; D <: T and siblings deferred/denied.
        assert!(
            provider
                .resolve_instance_field(sub_ptr, inst_via_sub)
                .is_some()
        );
        assert!(
            provider
                .resolve_instance_field(sub_ptr, inst_via_grand)
                .is_some()
        );
        assert!(
            provider
                .resolve_instance_field(sub_ptr, inst_via_base)
                .is_none()
        );
        assert!(
            provider
                .resolve_instance_field(sub_ptr, inst_via_other_pkg_sib)
                .is_none()
        );
        assert!(
            provider
                .resolve_instance_field(sub_ptr, inst_via_same_pkg_sib)
                .is_none()
        );

        // Cross-package subclass static field folding: allowed via Base, Sub, or Sibling.
        assert!(
            provider
                .resolve_static_field(sub_ptr, stat_via_base)
                .is_some()
        );
        assert!(
            provider
                .resolve_static_field(sub_ptr, stat_via_sub)
                .is_some()
        );
        assert!(
            provider
                .resolve_static_field(sub_ptr, stat_via_sibling)
                .is_some()
        );

        // Same-package non-subclass field folding: allowed.
        assert!(
            provider
                .resolve_instance_field(same_pkg_ptr, peer_inst_field)
                .is_some()
        );
        assert!(
            provider
                .resolve_static_field(same_pkg_ptr, peer_static_field)
                .is_some()
        );

        // Unrelated cross-package class field folding: denied.
        assert!(
            provider
                .resolve_instance_field(unrel_ptr, outsider_inst_field)
                .is_none()
        );
        assert!(
            provider
                .resolve_static_field(unrel_ptr, outsider_static_field)
                .is_none()
        );

        let can_inline = |caller_ptr: usize, kind: u32, cp_idx: u16| -> bool {
            let mut called = false;
            let ok =
                provider.with_inline_callee(caller_ptr, kind, cp_idx, &mut |_, _, _, _, _, _| {
                    called = true;
                });
            ok && called
        };

        // Cross-package subclass protected instance methods: T <: D allowed; Base & siblings denied.
        assert!(can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            call_via_sub
        ));
        assert!(can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            call_via_grand
        ));
        assert!(!can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            call_via_base
        ));
        assert!(!can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            call_via_other_pkg_sib
        ));
        assert!(!can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            call_via_same_pkg_sib
        ));

        // Cross-package subclass protected static methods: allowed via Base, Sub, or Sibling.
        assert!(can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_STATIC,
            static_call_via_base
        ));
        assert!(can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_STATIC,
            static_call_via_sub
        ));
        assert!(can_inline(
            sub_ptr,
            ristretto_jit::fast::FAST_INVOKE_STATIC,
            static_call_via_sibling
        ));

        // Same-package non-subclass: allowed for final/static protected methods.
        assert!(can_inline(
            same_pkg_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            peer_final_call
        ));
        assert!(can_inline(
            same_pkg_ptr,
            ristretto_jit::fast::FAST_INVOKE_STATIC,
            peer_static_call
        ));

        // Unrelated cross-package class: denied even when CHA would devirtualize to a public override!
        assert!(!can_inline(
            unrel_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            outsider_final_call
        ));
        assert!(!can_inline(
            unrel_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            outsider_widened_call
        ));
        assert!(!can_inline(
            unrel_ptr,
            ristretto_jit::fast::FAST_INVOKE_STATIC,
            outsider_static_call
        ));

        // Also test CHA single-target devirtualization specifically when Base is abstract and
        // Sub provides the sole public concrete override of a protected base method.
        let (abs_base, _, _) = build_hierarchy_class(
            "pkgd/AbsBase",
            None,
            &[],
            &[(
                "secret",
                "()I",
                MethodAccessFlags::PROTECTED | MethodAccessFlags::ABSTRACT,
            )],
            &[],
            &[],
        )?;
        let (pub_impl, _, _) = build_hierarchy_class(
            "pkge/PubImpl",
            Some(abs_base.clone()),
            &[],
            &[("secret", "()I", MethodAccessFlags::PUBLIC)],
            &[],
            &[],
        )?;
        let (cha_unrel, _, cha_unrel_calls) = build_hierarchy_class(
            "pkgf/Outsider",
            None,
            &[],
            &[],
            &[],
            &[("pkgd/AbsBase", "secret", "()I")],
        )?;
        let (cha_same_pkg, _, cha_peer_calls) = build_hierarchy_class(
            "pkgd/Peer",
            None,
            &[],
            &[],
            &[],
            &[("pkgd/AbsBase", "secret", "()I")],
        )?;
        if let Some(c) = &compiler {
            let mut cha = c
                .cha
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cha.record_linked(&abs_base);
            cha.record_linked(&pub_impl);
            cha.record_linked(&cha_unrel);
            cha.record_linked(&cha_same_pkg);
        }
        let mut cha_by_ptr = ahash::AHashMap::default();
        let mut cha_by_name = ahash::AHashMap::default();
        for cls in [&abs_base, &pub_impl, &cha_unrel, &cha_same_pkg] {
            register_inline_class(cls, &mut cha_by_ptr, &mut cha_by_name);
        }
        let cha_unrel_ptr = cha_by_name
            .get("pkgf/Outsider")
            .map_or(0, |o| Arc::as_ptr(o) as usize);
        let cha_peer_ptr = cha_by_name
            .get("pkgd/Peer")
            .map_or(0, |o| Arc::as_ptr(o) as usize);
        let cha_provider = VmInlineProvider {
            ctx: InlineContext {
                compiler: compiler.as_ref(),
                gc: &gc,
                method_registry: &method_registry,
                reg_vm_cache: &reg_vm_cache,
                verify_mode: ristretto_classfile::VerifyMode::None,
                finalization_enabled: false,
                can_redefine_classes: false,
            },
            allow_inlining: true,
            is_tier2: true,
            root_method_key: 2,
            root_compile_id: 2,
            root_is_clinit_ptr: None,
            by_ptr: cha_by_ptr,
            by_name: cha_by_name,
            speculative_by_site: ahash::AHashMap::default(),
            megamorphic_sites: ahash::AHashSet::default(),
            partial_megamorphic_sites: ahash::AHashSet::default(),
            is_mega_specialized: false,
            mega_profile_threshold: None,
        };
        let can_inline_cha = |caller_ptr: usize, cp_idx: u16| -> bool {
            let mut called = false;
            let ok = cha_provider.with_inline_callee(
                caller_ptr,
                ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
                cp_idx,
                &mut |_, _, _, _, _, _| {
                    called = true;
                },
            );
            ok && called
        };
        let [cha_peer_cp] = cha_peer_calls;
        let [cha_unrel_cp] = cha_unrel_calls;
        if compiler.is_some() {
            // Same-package caller CAN CHA-devirtualize AbsBase.secret -> PubImpl.secret.
            assert!(can_inline_cha(cha_peer_ptr, cha_peer_cp));
        }
        // Cross-package unrelated caller MUST NOT CHA-devirtualize AbsBase.secret -> PubImpl.secret!
        assert!(!can_inline_cha(cha_unrel_ptr, cha_unrel_cp));
        Ok(())
    }
}
