use super::super::policy::{
    is_daemon_blocking_method, is_jdk_class_name, is_stack_sensitive_method,
};
use super::super::{Compiler, RecordedIndyTarget, cache_key, cha};
use super::{InlineContext, PreloadedIndySite, SpeculativeTarget, VmInlineProvider};
use crate::{Thread, VM};
use ristretto_classloader::{Class, Method};
use std::collections::VecDeque;
use std::sync::Arc;

fn register_inline_owner(
    owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    let ptr = Arc::as_ptr(owner) as usize;
    by_ptr.insert(ptr, owner.clone());
    if owner.mh_thunk.is_none() {
        by_name
            .entry(owner.class.name().to_owned())
            .or_insert_with(|| owner.clone());
    }
    let mut current = owner.class.parent().ok().flatten();
    while let Some(cur) = current {
        if by_name.contains_key(cur.name()) {
            break;
        }
        let cur_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
            class_file: cur.current_class_file(),
            class: cur.clone(),
            mh_thunk: None,
        });
        let cur_ptr = Arc::as_ptr(&cur_owner) as usize;
        by_name.insert(cur.name().to_owned(), cur_owner.clone());
        by_ptr.insert(cur_ptr, cur_owner);
        current = cur.parent().ok().flatten();
    }
}

pub(super) fn same_class_loader(a: &Class, b: &Class) -> bool {
    match (a.class_loader(), b.class_loader()) {
        (Ok(None), Ok(None)) => true,
        (Ok(Some(la)), Ok(Some(lb))) => Arc::ptr_eq(&la, &lb),
        _ => false,
    }
}

pub(super) fn register_inline_class_owner(
    class: &Arc<Class>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) -> Arc<crate::fast_jit::CompiledClassOwner> {
    if let Some(existing) = by_name.get(class.name()) {
        if Arc::ptr_eq(&existing.class, class) {
            return existing.clone();
        }
        // Same binary name from a distinct class loader: fall back to checking `by_ptr`.
        if let Some(other) = by_ptr
            .values()
            .find(|o| o.mh_thunk.is_none() && Arc::ptr_eq(&o.class, class))
        {
            return other.clone();
        }
    }
    let owner = Arc::new(crate::fast_jit::CompiledClassOwner {
        class_file: class.current_class_file(),
        class: class.clone(),
        mh_thunk: None,
    });
    register_inline_owner(&owner, by_ptr, by_name);
    owner
}

pub(super) fn register_inline_class(
    class: &Arc<Class>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    let _ = register_inline_class_owner(class, by_ptr, by_name);
}

/// Returns `true` if initializing `class` per JVMS §5.5 is guaranteed to execute zero `<clinit>`
/// bytecode and zero initialization side effects (no uninitialized superclass has `<clinit>`,
/// JFR event auto-registration, or `static final String` `ConstantValue` initialization; no
/// uninitialized superinterface has `<clinit>`; and no ancestor is currently initializing or
/// previously failed initialization).
pub(super) fn has_trivial_init_chain(class: &Arc<Class>) -> bool {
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

pub(super) fn compatible_inline_loader(caller: &Class, target: &Class) -> bool {
    // JVMS §5.3.2 / `ClassLoader.preDefineClass` prohibits user class loaders from defining any
    // class in package `java.*`, so every class loader delegates `java/*` to the permanent
    // bootstrap loader. Allowing any caller loader to inline permanent bootstrap `java/*` methods
    // (subject to `can_inline_target_method`'s public + bootstrap-descriptor + `java.base` checks)
    // enables inlining `PriorityQueue`, `String`, `Arrays`, etc. inside `URLClassLoader` apps.
    same_class_loader(caller, target)
        || (is_bootstrap_loader(target) && target.name().starts_with("java/"))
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

fn static_nest_member_of(member: &Arc<Class>, host: &Arc<Class>) -> bool {
    if !same_class_loader(member, host) || !member.same_runtime_package(host).unwrap_or(false) {
        return false;
    }
    let member_cf = member.class_file();
    let declared_host_matches = member_cf.attributes.iter().any(|attr| {
        if let ristretto_classfile::attributes::Attribute::NestHost {
            host_class_index, ..
        } = attr
        {
            member_cf
                .constant_pool
                .try_get_class(*host_class_index)
                .is_ok_and(|n| n.to_str_lossy().as_ref() == host.name())
        } else {
            false
        }
    });
    if !declared_host_matches {
        return false;
    }
    let host_cf = host.class_file();
    host_cf.attributes.iter().any(|attr| {
        if let ristretto_classfile::attributes::Attribute::NestMembers { class_indexes, .. } = attr
        {
            class_indexes.iter().any(|&idx| {
                host_cf
                    .constant_pool
                    .try_get_class(idx)
                    .is_ok_and(|n| n.to_str_lossy().as_ref() == member.name())
            })
        } else {
            false
        }
    })
}

/// Returns `true` if `a` and `b` are proven members of the exact same JVM nest (identical class,
/// verified JEP 371 dynamic hidden-class nestmates such as `LambdaMetafactory` proxies, or
/// mutually declared static `NestHost`/`NestMembers` classes).
pub(super) fn same_verified_nest(a: &Arc<Class>, b: &Arc<Class>) -> bool {
    if Arc::ptr_eq(a, b) {
        return true;
    }
    let dyn_a = a.dynamic_nest_host();
    let dyn_b = b.dynamic_nest_host();
    if let (Some(ha), Some(hb)) = (dyn_a, dyn_b) {
        return Arc::ptr_eq(ha, hb);
    }
    if let Some(ha) = dyn_a {
        return Arc::ptr_eq(ha, b) || static_nest_member_of(b, ha);
    }
    if let Some(hb) = dyn_b {
        return Arc::ptr_eq(hb, a) || static_nest_member_of(a, hb);
    }
    static_nest_member_of(a, b) || static_nest_member_of(b, a)
}

/// Checks JVMS §5.4.4 accessibility of a resolved method before inlining.
///
/// For non-static cross-package `protected` methods, requires `referenced_class` (`T`) to be
/// assignable to `caller_class` (`D`) so verified receivers cannot violate JVMS §4.10.1.8;
/// superclass symbolic references (`D <: T`) defer to the VM slow path.
pub(super) fn is_resolved_method_accessible_for_inline(
    caller_class: &Arc<Class>,
    referenced_class: &Arc<Class>,
    declaring: &Arc<Class>,
    method: &Arc<Method>,
) -> bool {
    if method.is_private() {
        return same_verified_nest(caller_class, declaring);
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

/// Returns `true` if `method` contains a heap allocation bytecode (`new`/`newarray`/`anewarray`/
/// `multianewarray`) outside a cold `new SomeException(...); athrow` sequence. Used on
/// single-threaded `wasm32` to avoid paying synchronous wide megamorphic bundling on
/// allocation-dominated factories/parsers whose runtime is dominated by allocation rather than
/// virtual dispatch.
pub(super) fn method_has_non_throw_alloc(method: &Method) -> bool {
    let code = method.code();
    code.iter().enumerate().any(|(idx, ins)| {
        let is_alloc = matches!(
            ins,
            ristretto_classfile::attributes::Instruction::New(_)
                | ristretto_classfile::attributes::Instruction::Newarray(_)
                | ristretto_classfile::attributes::Instruction::Anewarray(_)
                | ristretto_classfile::attributes::Instruction::Multianewarray(_, _)
        );
        if !is_alloc {
            return false;
        }
        let mut followed_by_athrow = false;
        for next in code.iter().skip(idx + 1).take(12) {
            if matches!(next, ristretto_classfile::attributes::Instruction::Athrow) {
                followed_by_athrow = true;
                break;
            }
            if matches!(
                next,
                ristretto_classfile::attributes::Instruction::Return
                    | ristretto_classfile::attributes::Instruction::Ireturn
                    | ristretto_classfile::attributes::Instruction::Lreturn
                    | ristretto_classfile::attributes::Instruction::Freturn
                    | ristretto_classfile::attributes::Instruction::Dreturn
                    | ristretto_classfile::attributes::Instruction::Areturn
                    | ristretto_classfile::attributes::Instruction::Putfield(_)
                    | ristretto_classfile::attributes::Instruction::Putstatic(_)
                    | ristretto_classfile::attributes::Instruction::Aastore
            ) {
                break;
            }
        }
        !followed_by_athrow
    })
}

pub(super) fn can_inline_target_method(
    ctx: &InlineContext<'_>,
    root_class: &Arc<Class>,
    caller_class: &Arc<Class>,
    declaring: &Arc<Class>,
    method: &Arc<Method>,
) -> bool {
    let same_caller_loader = same_class_loader(caller_class, declaring);
    if !(compatible_inline_loader(root_class, declaring)
        || (same_caller_loader && is_bootstrap_loader(declaring)))
    {
        return false;
    }
    if !same_caller_loader {
        let bootstrap_target_ok = method.is_public()
            && method_descriptor_is_bootstrap_only(method)
            && matches!(
                declaring.module_name().ok().flatten().as_deref(),
                Some("java.base" | "java.xml" | "java.desktop" | "java.sql" | "java.logging")
            );
        let bootstrap_higher_order_callback_ok = is_bootstrap_loader(caller_class)
            && same_class_loader(root_class, declaring)
            && method.is_public();
        if !bootstrap_target_ok && !bootstrap_higher_order_callback_ok {
            return false;
        }
    }
    if method.is_native()
        || method.is_abstract()
        || declaring.is_jfr_event_hierarchy()
        || (!declaring.is_verified_ok()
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
                    | ristretto_classfile::attributes::Instruction::Jsr(_)
                    | ristretto_classfile::attributes::Instruction::Jsr_w(_)
                    | ristretto_classfile::attributes::Instruction::Ret(_)
                    | ristretto_classfile::attributes::Instruction::Ret_w(_)
            )
        })
    {
        return false;
    }
    !ctx.method_registry
        .has_any_entry(declaring.name(), method.name(), method.descriptor())
}

/// Checks JIT inlining safety invariants for a pre-authorized `MethodHandle`/`LambdaForm` thunk
/// target (whose JVM visibility was already validated by `java.lang.invoke`).
pub(super) fn can_inline_mh_thunk_target(
    ctx: &InlineContext<'_>,
    root_class: &Arc<Class>,
    declaring: &Arc<Class>,
    method: &Arc<Method>,
) -> bool {
    if !compatible_inline_loader(root_class, declaring)
        && !is_bootstrap_loader(declaring)
        && !same_class_loader(root_class, declaring)
    {
        return false;
    }
    if !root_class.is_unloadable() && declaring.is_unloadable() && !declaring.is_hidden() {
        return false;
    }
    if method.is_native()
        || method.is_abstract()
        || declaring.is_jfr_event_hierarchy()
        || (!declaring.is_verified_ok()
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
                    | ristretto_classfile::attributes::Instruction::Jsr(_)
                    | ristretto_classfile::attributes::Instruction::Jsr_w(_)
                    | ristretto_classfile::attributes::Instruction::Ret(_)
                    | ristretto_classfile::attributes::Instruction::Ret_w(_)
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
    callee_fn: Option<&ristretto_jit::fast::FastFunction>,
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
        || callee_fn.is_some_and(|cf| {
            cf.ic_table()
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
    // Prioritize complete (non-guarded) caller-local PIC receivers from `old_fn` / `callee_fn`
    // FIRST, then global/interpreter profiles, and append `guarded_miss` fallback receivers LAST
    // so a cold 0.01% guarded miss never displaces already-specialized hot primary targets.
    if let Some(old) = old_fn {
        for tid in old
            .ic_table()
            .observed_non_guarded_call_receivers_for_method(method_key, bci)
        {
            push_unique(tid);
        }
    }
    if let Some(cf) = callee_fn {
        for tid in cf
            .ic_table()
            .observed_non_guarded_call_receivers_for_method(method_key, bci)
        {
            push_unique(tid);
        }
    }
    if let Some(c) = ctx.compiler {
        for tid in c.observed_call_receivers(method_key, bci) {
            push_unique(tid);
        }
    }
    for tid in ctx.reg_vm_cache.observed_call_receivers(cur_method, bci) {
        push_unique(tid);
    }
    if let Some(old) = old_fn {
        for tid in old
            .ic_table()
            .observed_guarded_miss_call_receivers_for_method(method_key, bci)
        {
            push_unique(tid);
        }
    }
    if let Some(cf) = callee_fn {
        for tid in cf
            .ic_table()
            .observed_guarded_miss_call_receivers_for_method(method_key, bci)
        {
            push_unique(tid);
        }
    }
    tids
}

fn take_first_n_distinct_methods(
    targets: Vec<(u32, Arc<Class>, Arc<Method>)>,
    max_methods: usize,
) -> Vec<(u32, Arc<Class>, Arc<Method>)> {
    let mut kept_methods = ahash::AHashSet::default();
    let mut out = Vec::with_capacity(targets.len());
    for (tid, cls, method) in targets {
        let key = (Arc::as_ptr(&cls) as usize, cache_key(&method));
        if kept_methods.contains(&key) || kept_methods.len() < max_methods {
            kept_methods.insert(key);
            out.push((tid, cls, method));
        }
    }
    out
}

type ResolvedSpeculativeTargets = (Vec<(u32, Arc<Class>, Arc<Method>)>, usize);

fn resolve_speculative_tids(
    ctx: &InlineContext<'_>,
    root_class: &Arc<Class>,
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
            root_class,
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
    clippy::fn_params_excessive_bools,
    reason = "shared CHA + profile-guided speculative target preload helper"
)]
#[expect(
    clippy::too_many_lines,
    reason = "handles CHA, grouped method-monomorphic/bimorphic, and Tier-3 partial-megamorphic resolution"
)]
fn preload_speculative_and_cha_targets(
    ctx: &InlineContext<'_>,
    root_class: &Arc<Class>,
    root_method_key: usize,
    root_compile_id: u64,
    cur_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    cur_method: &Arc<Method>,
    old_fn: Option<&ristretto_jit::fast::FastFunction>,
    is_tier2: bool,
    allow_partial_mega: bool,
    root_has_loop: bool,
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
    stabilized_loop_callees: &mut ahash::AHashSet<usize>,
    used_mega_profile: &mut bool,
    has_bundled_mega_callee: &mut bool,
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
            && compatible_inline_loader(root_class, &cha_rm.declaring_class)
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
    let callee_compiled = if depth > 0 {
        ctx.compiler
            .and_then(|c| c.lookup_fast_compiled(cur_method))
    } else {
        None
    };
    let callee_fn = callee_compiled.as_deref();
    let site_is_mega = ctx.compiler.is_some_and(|c| {
        c.is_call_site_megamorphic(cur_method_key, bci_u32)
            || c.has_cached_mega_targets(cur_method_key, bci_u32)
    }) || old_fn.is_some_and(|old| {
        old.ic_table()
            .is_call_site_megamorphic_for_method(cur_method_key, bci_u32)
    }) || callee_fn.is_some_and(|cf| {
        cf.ic_table()
            .is_call_site_megamorphic_for_method(cur_method_key, bci_u32)
    });
    let (resolved_targets, is_partial_mega) = if site_is_mega {
        megamorphic_sites.insert((Arc::as_ptr(cur_owner) as usize, bci));
        if depth <= 8 {
            let mega_top_k: usize = if cfg!(target_family = "wasm") {
                384
            } else if cfg!(any(
                all(target_arch = "powerpc64", target_endian = "big"),
                all(target_arch = "mips", target_endian = "little")
            )) {
                // Keep Tier-4 megamorphic bundles compact for Cell PPE's 32 KiB L1I and
                // PS2 R5900's 16 KiB L1I (no L2 cache).
                24
            } else {
                48
            };
            let (old_entries, old_total) = old_fn.map_or((Vec::new(), 0), |old| {
                old.ic_table().hot_megamorphic_targets_for_method(
                    cur_method_key,
                    bci_u32,
                    mega_top_k,
                )
            });
            let (hot_entries, total_hits, from_old_fn) = if old_total > 0 {
                (old_entries, old_total, true)
            } else if let Some(cf) = callee_fn {
                let (e, t) = cf.ic_table().hot_megamorphic_targets_for_method(
                    cur_method_key,
                    bci_u32,
                    mega_top_k,
                );
                (e, t, false)
            } else {
                (old_entries, old_total, true)
            };
            let min_total = u64::from(if cfg!(target_family = "wasm") {
                if root_has_loop {
                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_WASM_THRESHOLD
                } else {
                    ristretto_jit::fast::CallIcMega::MEGA_PROFILE_LOOPFREE_WASM_THRESHOLD
                }
            } else {
                ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD
            });
            // Fast path: if all observed receivers (5..=24 subclasses that overflowed the 4-entry
            // PIC) inherit the exact same 1..=3 concrete methods (e.g. `ProtectedModeSegment`
            // subclasses sharing `translateAddressRead` / `checkAddress` / `StackSegment.checkAddress`),
            // promote them immediately at Tier-2 as a normal grouped inline instead of waiting for
            // Tier-3 or clamping child inline depth. Also merge observed PIC/VM receivers when
            // `hot_entries` is empty or small (e.g. a call site marked megamorphic globally across
            // callers whose inlined site in this caller only saw 1..4 receivers in a PIC).
            let mut all_tids: Vec<u32> = hot_entries.iter().map(|&(tid, _)| tid).collect();
            let used_observed_fallback = all_tids.is_empty();
            if all_tids.len() <= 24 {
                let mut push_unique = |tid: u32| {
                    if tid != 0 && !all_tids.contains(&tid) {
                        all_tids.push(tid);
                    }
                };
                if let Some(old) = old_fn {
                    for tid in old
                        .ic_table()
                        .observed_all_non_guarded_call_receivers_for_method(
                            cur_method_key,
                            bci_u32,
                            25,
                        )
                    {
                        push_unique(tid);
                    }
                }
                if let Some(cf) = callee_fn {
                    for tid in cf
                        .ic_table()
                        .observed_all_non_guarded_call_receivers_for_method(
                            cur_method_key,
                            bci_u32,
                            25,
                        )
                    {
                        push_unique(tid);
                    }
                }
                if let Some(c) = ctx.compiler {
                    for tid in c.observed_call_receivers_all(cur_method_key, bci_u32) {
                        push_unique(tid);
                    }
                }
                for tid in ctx
                    .reg_vm_cache
                    .observed_call_receivers(cur_method, bci_u32)
                {
                    push_unique(tid);
                }
                if let Some(old) = old_fn {
                    for tid in old
                        .ic_table()
                        .observed_all_guarded_miss_call_receivers_for_method(
                            cur_method_key,
                            bci_u32,
                            25,
                        )
                    {
                        push_unique(tid);
                    }
                }
                if let Some(cf) = callee_fn {
                    for tid in cf
                        .ic_table()
                        .observed_all_guarded_miss_call_receivers_for_method(
                            cur_method_key,
                            bci_u32,
                            25,
                        )
                    {
                        push_unique(tid);
                    }
                }
            }
            let (grouped_targets, grouped_distinct) = if (total_hits >= 16
                || used_observed_fallback)
                && !all_tids.is_empty()
                && all_tids.len() <= 24
            {
                resolve_speculative_tids(
                    ctx,
                    root_class,
                    cur_owner,
                    target_class,
                    resolved,
                    is_interface,
                    &all_tids,
                )
            } else {
                (Vec::new(), usize::MAX)
            };
            let site_min_total = if cfg!(target_family = "wasm")
                && hot_entries.len() >= 16
                && old_fn.is_none_or(|o| o.tier() < 3)
            {
                min_total.max(
                    (hot_entries.len().min(256) as u64).saturating_mul(if root_has_loop {
                        12_000
                    } else {
                        32_000
                    }),
                )
            } else {
                min_total
            };
            let top_hits = hot_entries.first().map_or(0, |&(_, hits)| u64::from(hits));
            let site_hot_enough =
                if cfg!(target_family = "wasm") && old_fn.is_none_or(|o| o.tier() < 3) {
                    top_hits >= min_total && total_hits >= site_min_total
                } else {
                    total_hits >= site_min_total
                };
            if !grouped_targets.is_empty()
                && grouped_targets.len() == all_tids.len()
                && grouped_distinct <= 3
            {
                (grouped_targets, false)
            } else if (old_fn.is_some() || callee_fn.is_some())
                && from_old_fn
                && allow_partial_mega
                && site_hot_enough
                && (!cfg!(target_family = "wasm") || root_has_loop || depth == 0)
            {
                // On `wasm32`, accumulate observed receiver frequencies across incremental T3->T3->T4
                // expansions so newly hot phase-2 receivers union cleanly with phase-1 receivers
                // without ever dropping back to slow unspecialized T2.
                let selected_tids: Vec<u32> = if cfg!(target_family = "wasm")
                    && let Some(compiler) = ctx.compiler
                {
                    compiler.merge_and_select_mega_targets(
                        cur_method_key,
                        bci_u32,
                        &hot_entries,
                        mega_top_k,
                        4_000,
                    )
                } else {
                    let share_denom: u64 = 1000;
                    hot_entries
                        .into_iter()
                        .filter(|&(_, hits)| {
                            u64::from(hits).saturating_mul(share_denom) >= total_hits
                        })
                        .take(mega_top_k)
                        .map(|(tid, _)| tid)
                        .collect()
                };
                if selected_tids.is_empty() {
                    return;
                }
                let (sel_targets, sel_distinct) = resolve_speculative_tids(
                    ctx,
                    root_class,
                    cur_owner,
                    target_class,
                    resolved,
                    is_interface,
                    &selected_tids,
                );
                if sel_targets.is_empty() {
                    return;
                }
                // On single-threaded `wasm32`, compiling a multi-function partial-megamorphic
                // bundle runs synchronously on the mutator thread. Skip wide megamorphic bundling
                // for allocation-dominated factories/parsers (where either the caller loop or at
                // least half of the target arms allocate heap objects) unless hotness is extreme,
                // because virtual dispatch is a tiny fraction of allocation cost and cannot
                // amortize synchronous mega-bundle compilation.
                if cfg!(target_family = "wasm")
                    && sel_distinct > 2
                    && old_fn.is_none_or(|o| o.tier() < 3)
                    && top_hits < 2_000_000
                {
                    let root_allocs = method_has_non_throw_alloc(cur_method);
                    let alloc_targets = sel_targets
                        .iter()
                        .filter(|(_, _, m)| method_has_non_throw_alloc(m))
                        .count();
                    if root_allocs || alloc_targets.saturating_mul(2) >= sel_targets.len() {
                        return;
                    }
                }
                // Only mark the root method as `used_mega_profile` when the root itself (`depth == 0`)
                // owns the megamorphic site; when an inner bundled callee (`depth >= 1`) owns it,
                // keep the outer wrapper's inline budget compact (`has_bundled_mega_callee` gives
                // the full megamorphic budget exclusively to the bundled inner loop).
                if depth == 0 {
                    *used_mega_profile = true;
                }
                if cfg!(target_family = "wasm")
                    && (1..=4).contains(&depth)
                    && root_has_loop
                    && ctx
                        .compiler
                        .is_some_and(|c| c.is_stabilized_mega_callee(cur_method_key))
                {
                    stabilized_loop_callees.insert(Arc::as_ptr(cur_method) as usize);
                    *has_bundled_mega_callee = true;
                }
                (sel_targets, sel_distinct > 2)
            } else if cfg!(target_family = "wasm")
                && (1..=4).contains(&depth)
                && allow_partial_mega
                && root_has_loop
                && let Some(compiler) = ctx.compiler
                && let Some(cf) = callee_fn
                && (cf.tier() >= 4 || compiler.is_stabilized_mega_callee(cur_method_key))
                && old_fn.is_some_and(|old| {
                    old.ic_table().references_target_addr(cf.entry_point_addr())
                        || old
                            .ic_table()
                            .bundled_root_method_ptrs()
                            .contains(&cur_method_key)
                })
            {
                // Stabilized Tier-4 megamorphic inner loop callee actively targeted by this outer
                // loop: replay its accumulated Top-K targets into the unified `.wasm` bundle.
                let selected_tids =
                    compiler.select_cached_mega_targets(cur_method_key, bci_u32, mega_top_k, 4_000);
                if selected_tids.is_empty() {
                    return;
                }
                let (sel_targets, sel_distinct) = resolve_speculative_tids(
                    ctx,
                    root_class,
                    cur_owner,
                    target_class,
                    resolved,
                    is_interface,
                    &selected_tids,
                );
                if sel_targets.is_empty() {
                    return;
                }
                stabilized_loop_callees.insert(Arc::as_ptr(cur_method) as usize);
                *has_bundled_mega_callee = true;
                (sel_targets, sel_distinct > 2)
            } else if !grouped_targets.is_empty()
                && all_tids.len() <= 8
                && old_fn.is_none_or(|o| o.tier() < 2)
            {
                // Modestly polymorphic site (5..=8 observed subclasses across the VM, e.g. memory
                // regions or segment types): preserve guarded inline specialization for the top 3
                // distinct target methods on initial Tier-2 compile, but if a Tier-2 method still
                // hits guarded misses, let it transition to `CallIcMega` so Tier-3 specializes the
                // genuinely hottest receivers by runtime frequency.
                let capped = take_first_n_distinct_methods(grouped_targets, 3);
                if capped.is_empty() {
                    return;
                }
                (capped, false)
            } else {
                return;
            }
        } else {
            return;
        }
    } else {
        // 2. Otherwise collect profile-guided concrete receiver classes (up to 4 arbitrary targets,
        //    or up to 8 concrete subclasses when they collapse to <= 3 unique target methods).
        if depth > 8 {
            return;
        }
        let tids = collect_observed_tids(ctx, cur_method, old_fn, callee_fn, depth == 0, bci_u32);
        if tids.is_empty() {
            return;
        }
        let (sel_targets, sel_distinct) = resolve_speculative_tids(
            ctx,
            root_class,
            cur_owner,
            target_class,
            resolved,
            is_interface,
            &tids,
        );
        if tids.len() > 4 && (sel_distinct == 0 || sel_distinct > 3) {
            // If global/callee-wide profiles exceed 3 distinct target methods, fall back to
            // complete (non-guarded) caller-local receivers observed on `old_fn` alone before
            // truncating or declaring this site megamorphic. Never substitute a partial
            // `guarded_miss` CallIc as a complete local set, as it only records cold misses.
            let local_tids = old_fn.map_or_else(Vec::new, |old| {
                old.ic_table()
                    .observed_non_guarded_call_receivers_for_method(cur_method_key, bci_u32)
            });
            if !local_tids.is_empty() && local_tids.len() <= 4 {
                let (local_targets, local_distinct) = resolve_speculative_tids(
                    ctx,
                    root_class,
                    cur_owner,
                    target_class,
                    resolved,
                    is_interface,
                    &local_tids,
                );
                if !local_targets.is_empty() && local_distinct <= 3 {
                    (local_targets, false)
                } else if tids.len() <= 8
                    && !sel_targets.is_empty()
                    && old_fn.is_none_or(|o| o.tier() < 2)
                {
                    (take_first_n_distinct_methods(sel_targets, 3), false)
                } else {
                    megamorphic_sites.insert((Arc::as_ptr(cur_owner) as usize, bci));
                    return;
                }
            } else if tids.len() <= 8
                && !sel_targets.is_empty()
                && old_fn.is_none_or(|o| o.tier() < 2)
            {
                (take_first_n_distinct_methods(sel_targets, 3), false)
            } else {
                megamorphic_sites.insert((Arc::as_ptr(cur_owner) as usize, bci));
                return;
            }
        } else if sel_targets.is_empty() {
            return;
        } else {
            (sel_targets, false)
        }
    };
    let mut specs = Vec::with_capacity(resolved_targets.len());
    for (tid, declaring_class, method) in resolved_targets {
        register_inline_class(&declaring_class, by_ptr, by_name);
        // Register the concrete receiver class and its superclass chain up to `declaring_class`
        // so context-sensitive `this.*` devirtualization (`with_tids_callees`) inside inlined
        // base-class methods always finds subclass overrides in `by_name`/`by_ptr`.
        if let Some(recv_cls) = cha::class_for_type_id(ctx.gc, tid) {
            let mut cur = Some(recv_cls);
            while let Some(c) = cur {
                if !compatible_inline_loader(root_class, &c) {
                    break;
                }
                register_inline_class(&c, by_ptr, by_name);
                if Arc::ptr_eq(&c, &declaring_class) {
                    break;
                }
                cur = c.parent().ok().flatten();
            }
        }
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

/// Computes normal-control-flow reachability from bytecode entry (`idx = 0`), intentionally
/// excluding exception-handler-only `catch` blocks so inline-provider BFS preloading focuses its
/// method budget on hot call graphs instead of cold logging/recovery handlers.
fn preload_hot_mask(instructions: &[ristretto_classfile::attributes::Instruction]) -> Vec<bool> {
    use ristretto_classfile::attributes::Instruction;
    let n = instructions.len();
    let mut mask = vec![false; n];
    if n == 0 {
        return mask;
    }
    let pcs: Vec<usize> = Instruction::with_offsets(instructions)
        .map(|(pc, _)| pc)
        .collect();
    let mut work = vec![0usize];
    if let Some(first) = mask.first_mut() {
        *first = true;
    }
    while let Some(idx) = work.pop() {
        let (Some(ins), Some(&pc)) = (instructions.get(idx), pcs.get(idx)) else {
            continue;
        };
        let falls_through = !matches!(
            ins,
            Instruction::Goto(_)
                | Instruction::Goto_w(_)
                | Instruction::Tableswitch { .. }
                | Instruction::Lookupswitch { .. }
                | Instruction::Ret(_)
                | Instruction::Ret_w(_)
                | Instruction::Return
                | Instruction::Ireturn
                | Instruction::Lreturn
                | Instruction::Freturn
                | Instruction::Dreturn
                | Instruction::Areturn
                | Instruction::Athrow
        );
        if falls_through
            && let Some(next_slot) = mask.get_mut(idx + 1)
            && !*next_slot
        {
            *next_slot = true;
            work.push(idx + 1);
        }
        for off in ins.branch_offsets() {
            if let Ok(target_pc) = usize::try_from(pc.cast_signed().wrapping_add(off as isize))
                && let Ok(target_idx) = pcs.binary_search(&target_pc)
                && let Some(target_slot) = mask.get_mut(target_idx)
                && !*target_slot
            {
                *target_slot = true;
                work.push(target_idx);
            }
        }
    }
    mask
}

async fn preload_async_field_array_class(
    cp: &ristretto_classfile::ConstantPool<'_>,
    name_and_type_index: u16,
    caller_class: &Arc<Class>,
    root_loader: Option<&Arc<ristretto_classloader::ClassLoader>>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    let Ok((_, desc_idx)) = cp.try_get_name_and_type(name_and_type_index) else {
        return;
    };
    let Ok(raw_desc) = cp.try_get_utf8(*desc_idx) else {
        return;
    };
    let descriptor = raw_desc.to_str_lossy();
    let Some(comp) = descriptor
        .strip_prefix("[L")
        .and_then(|s| s.strip_suffix(';'))
    else {
        return;
    };
    let Some(loader) = caller_class
        .class_loader()
        .ok()
        .flatten()
        .or_else(|| root_loader.cloned())
    else {
        return;
    };
    if !by_name.contains_key(comp)
        && let Ok(comp_jstr) = ristretto_classfile::JavaStr::try_from_str(comp)
        && let Some(loaded) = loader.find_loaded(comp_jstr).await
        && compatible_inline_loader(caller_class, &loaded)
    {
        register_inline_class(&loaded, by_ptr, by_name);
    }
    if !by_name.contains_key(descriptor.as_ref())
        && let Some(loaded) = loader.find_loaded(raw_desc).await
        && compatible_inline_loader(caller_class, &loaded)
    {
        register_inline_class(&loaded, by_ptr, by_name);
    }
}

fn preload_sync_class_if_linked(
    compiler: &Compiler,
    caller_class: &Arc<Class>,
    name: &str,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    if by_name.contains_key(name) {
        return;
    }
    let loaded = {
        let cha = compiler.cha.read();
        cha.find_linked_class(name, |c| compatible_inline_loader(caller_class, c))
    };
    if let Some(cls) = loaded {
        register_inline_class(&cls, by_ptr, by_name);
    }
}

fn preload_sync_field_array_class(
    compiler: &Compiler,
    cp: &ristretto_classfile::ConstantPool<'_>,
    name_and_type_index: u16,
    caller_class: &Arc<Class>,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
) {
    let Ok((_, desc_idx)) = cp.try_get_name_and_type(name_and_type_index) else {
        return;
    };
    let Ok(raw_desc) = cp.try_get_utf8(*desc_idx) else {
        return;
    };
    let descriptor = raw_desc.to_str_lossy();
    let Some(comp) = descriptor
        .strip_prefix("[L")
        .and_then(|s| s.strip_suffix(';'))
    else {
        return;
    };
    preload_sync_class_if_linked(compiler, caller_class, comp, by_ptr, by_name);
    preload_sync_class_if_linked(compiler, caller_class, descriptor.as_ref(), by_ptr, by_name);
}

#[expect(
    clippy::too_many_lines,
    reason = "inline provider preloads bounded bytecode call graphs with CHA, profile targets, and security/loader guards"
)]
pub(in crate::jit) async fn preload_inline_provider<'a>(
    vm: &'a VM,
    thread: &Thread,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
    root_compile_id: u64,
    wide_inline_budget: bool,
) -> VmInlineProvider<'a> {
    let root_is_jdk = is_jdk_class_name(root_owner.class.name());
    let wasm_app_spec = cfg!(target_family = "wasm") && !root_is_jdk;
    let preload_max_depth: usize = if wasm_app_spec { 5 } else { 3 };
    let preload_max_methods: usize = if wasm_app_spec { 64 } else { 32 };

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    let mut methods_by_ptr = ahash::AHashMap::default();
    let indy_sites = ahash::AHashMap::default();
    let mut speculative_by_site = ahash::AHashMap::default();
    let mut megamorphic_sites = ahash::AHashSet::default();
    let mut partial_megamorphic_sites = ahash::AHashSet::default();
    let mut stabilized_loop_callees = ahash::AHashSet::default();
    let mut used_mega_profile = false;
    let mut has_bundled_mega_callee = false;
    register_inline_owner(root_owner, &mut by_ptr, &mut by_name);
    methods_by_ptr.insert(Arc::as_ptr(root_method) as usize, root_method.clone());

    let allow_speculative_preload =
        !root_is_jdk && thread.active_security_manager().await.is_none();
    let root_loader = root_owner.class.class_loader().ok().flatten();
    let ctx = InlineContext::from_vm(vm);

    {
        let mut visited_methods = ahash::AHashSet::default();
        visited_methods.insert(cache_key(root_method));
        let mut worklist = VecDeque::from([(root_owner.clone(), root_method.clone(), 0usize)]);

        while let Some((cur_owner, cur_method, depth)) = worklist.pop_front() {
            methods_by_ptr
                .entry(Arc::as_ptr(&cur_method) as usize)
                .or_insert_with(|| cur_method.clone());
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
            let hot_mask = preload_hot_mask(instructions);
            for (ins_idx, (bci, ins)) in
                ristretto_classfile::attributes::Instruction::with_offsets(instructions).enumerate()
            {
                let is_hot = hot_mask.get(ins_idx).copied().unwrap_or(false);
                let (class_index, method_nat, invoke_cp, is_virtual, is_interface) = match ins {
                    ristretto_classfile::attributes::Instruction::Invokestatic(i)
                    | ristretto_classfile::attributes::Instruction::Invokespecial(i)
                        if is_hot =>
                    {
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
                    ristretto_classfile::attributes::Instruction::Invokevirtual(i) if is_hot => {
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
                    ristretto_classfile::attributes::Instruction::Invokeinterface(i, _)
                        if is_hot =>
                    {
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
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            if matches!(
                                ins,
                                ristretto_classfile::attributes::Instruction::Getfield(_)
                                    | ristretto_classfile::attributes::Instruction::Getstatic(_)
                            ) {
                                preload_async_field_array_class(
                                    cp,
                                    *name_and_type_index,
                                    &cur_owner.class,
                                    root_loader.as_ref(),
                                    &mut by_ptr,
                                    &mut by_name,
                                )
                                .await;
                            }
                            (*class_index, None, 0, false, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Anewarray(i) => {
                        if let Ok(comp_name) = cp.try_get_class(*i)
                            && let Some(loader) = cur_owner
                                .class
                                .class_loader()
                                .ok()
                                .flatten()
                                .or_else(|| root_loader.clone())
                        {
                            let comp_str = comp_name.to_str_lossy();
                            let arr_name = if comp_str.starts_with('[') {
                                format!("[{comp_str}")
                            } else {
                                format!("[L{comp_str};")
                            };
                            if !by_name.contains_key(&arr_name)
                                && let Ok(arr_jstr) =
                                    ristretto_classfile::JavaStr::try_from_str(&arr_name)
                                && let Some(loaded) = loader.find_loaded(arr_jstr).await
                                && compatible_inline_loader(&cur_owner.class, &loaded)
                            {
                                register_inline_class(&loaded, &mut by_ptr, &mut by_name);
                            }
                        }
                        (*i, None, 0, false, false)
                    }
                    ristretto_classfile::attributes::Instruction::New(i) => {
                        (*i, None, 0, false, false)
                    }
                    ristretto_classfile::attributes::Instruction::Checkcast(i)
                    | ristretto_classfile::attributes::Instruction::Instanceof(i)
                        if is_hot =>
                    {
                        (*i, None, 0, false, false)
                    }
                    _ => continue,
                };
                let allow_eager_class_load = !matches!(
                    ins,
                    ristretto_classfile::attributes::Instruction::Checkcast(_)
                        | ristretto_classfile::attributes::Instruction::Instanceof(_)
                );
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
                } else if allow_eager_class_load
                    && allow_speculative_preload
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
                            &root_owner.class,
                            cache_key(root_method),
                            root_compile_id,
                            &cur_owner,
                            &cur_method,
                            None,
                            wasm_app_spec,
                            false,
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
                            &mut stabilized_loop_callees,
                            &mut used_mega_profile,
                            &mut has_bundled_mega_callee,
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

    for specs in speculative_by_site.values() {
        for spec in specs {
            methods_by_ptr
                .entry(Arc::as_ptr(&spec.method) as usize)
                .or_insert_with(|| spec.method.clone());
        }
    }

    let mut object_array_type_id = vm.cached_object_array_type_id();
    if let Some(loader) = &root_loader
        && let Ok(jstr) = ristretto_classfile::JavaStr::try_from_str("[Ljava/lang/Object;")
        && let Some(obj_arr) = loader.find_loaded(jstr).await
    {
        register_inline_class(&obj_arr, &mut by_ptr, &mut by_name);
        if object_array_type_id == 0
            && let Ok(tid) = obj_arr.gc_type_id(ctx.gc)
        {
            object_array_type_id = tid;
        }
    }

    VmInlineProvider {
        ctx,
        allow_inlining: !ctx.can_redefine_classes,
        is_tier2: false,
        wide_inline_budget: wide_inline_budget && !cfg!(target_family = "wasm"),
        is_mega_specialized: false,
        mega_profile_threshold: Some(if cfg!(target_family = "wasm") {
            let root_has_loop = root_method
                .code()
                .iter()
                .any(|ins| ins.branch_offsets().any(|off| off <= 0));
            if root_has_loop {
                ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_WASM_THRESHOLD
            } else {
                ristretto_jit::fast::CallIcMega::MEGA_PROFILE_LOOPFREE_WASM_THRESHOLD
            }
        } else {
            ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD
        }),
        root_class: root_owner.class.clone(),
        root_method_key: cache_key(root_method),
        root_compile_id,
        root_is_clinit_ptr: (root_method.name() == "<clinit>")
            .then_some(Arc::as_ptr(root_owner) as usize),
        by_ptr,
        by_name,
        methods_by_ptr,
        indy_sites,
        speculative_by_site,
        megamorphic_sites,
        partial_megamorphic_sites,
        stabilized_loop_callees,
        has_bundled_mega_callee,
        object_array_type_id,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    }
}

fn enqueue_hidden_sam_methods(
    target_class: &Arc<Class>,
    target_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    depth: usize,
    max_depth: usize,
    max_methods: usize,
    visited_methods: &mut ahash::AHashSet<usize>,
    worklist: &mut VecDeque<(Arc<crate::fast_jit::CompiledClassOwner>, Arc<Method>, usize)>,
) {
    if !target_class.is_hidden() || depth >= max_depth {
        return;
    }
    for m in target_class.methods() {
        if m.is_public()
            && !m.is_static()
            && m.name() != "<init>"
            && visited_methods.len() < max_methods
            && visited_methods.insert(cache_key(&m))
        {
            worklist.push_back((target_owner.clone(), m, depth + 1));
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "preloads recorded ConstantCallSite indy targets into inline provider maps and BFS worklist"
)]
fn preload_recorded_indy_site(
    ctx: &InlineContext<'_>,
    compiler: &Compiler,
    root_class: &Arc<Class>,
    cur_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    cur_method: &Arc<Method>,
    bci: usize,
    depth: usize,
    max_depth: usize,
    max_methods: usize,
    by_ptr: &mut ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: &mut ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
    methods_by_ptr: &mut ahash::AHashMap<usize, Arc<Method>>,
    indy_sites: &mut ahash::AHashMap<(usize, usize), PreloadedIndySite>,
    visited_methods: &mut ahash::AHashSet<usize>,
    worklist: &mut VecDeque<(Arc<crate::fast_jit::CompiledClassOwner>, Arc<Method>, usize)>,
) {
    let Some(recorded) = compiler.lookup_indy_target(cache_key(cur_method), bci) else {
        return;
    };
    match recorded {
        RecordedIndyTarget::Construct {
            target_class,
            ctor_method,
            ..
        } => {
            if !compatible_inline_loader(root_class, &target_class)
                || !can_inline_target_method(
                    ctx,
                    root_class,
                    &cur_owner.class,
                    &target_class,
                    &ctor_method,
                )
            {
                return;
            }
            register_inline_class(&target_class, by_ptr, by_name);
            let Some(target_owner) = by_name.get(target_class.name()).cloned() else {
                return;
            };
            methods_by_ptr
                .entry(Arc::as_ptr(&ctor_method) as usize)
                .or_insert_with(|| ctor_method.clone());
            indy_sites.insert(
                (Arc::as_ptr(cur_method) as usize, bci),
                PreloadedIndySite::Construct {
                    target_owner: target_owner.clone(),
                    ctor_method: ctor_method.clone(),
                },
            );
            if depth < max_depth
                && visited_methods.len() < max_methods
                && visited_methods.insert(cache_key(&ctor_method))
            {
                worklist.push_back((target_owner.clone(), ctor_method, depth + 1));
            }
            enqueue_hidden_sam_methods(
                &target_class,
                &target_owner,
                depth,
                max_depth,
                max_methods,
                visited_methods,
                worklist,
            );
        }
        RecordedIndyTarget::ConstantObject {
            target_class,
            type_id,
            object,
            encoded,
        } => {
            if object.raw_header().is_null() || !compatible_inline_loader(root_class, &target_class)
            {
                return;
            }
            register_inline_class(&target_class, by_ptr, by_name);
            indy_sites.insert(
                (Arc::as_ptr(cur_method) as usize, bci),
                PreloadedIndySite::ConstantObject {
                    type_id,
                    encoded_ptr: encoded,
                    object,
                },
            );
            if let Some(target_owner) = by_name.get(target_class.name()).cloned() {
                enqueue_hidden_sam_methods(
                    &target_class,
                    &target_owner,
                    depth,
                    max_depth,
                    max_methods,
                    visited_methods,
                    worklist,
                );
            }
        }
        RecordedIndyTarget::DirectCall {
            target_owner,
            target_method,
            has_receiver_null_check,
        } => {
            if target_owner.mh_thunk.is_some() {
                if !root_class.is_unloadable()
                    && target_owner.mh_thunk.as_ref().is_some_and(|t| {
                        t.has_unloadable_refs
                            && t.referenced_classes
                                .iter()
                                .any(|c| c.is_unloadable() && !c.is_hidden())
                    })
                {
                    return;
                }
                by_ptr.insert(Arc::as_ptr(&target_owner) as usize, target_owner.clone());
                if let Some(thunk) = &target_owner.mh_thunk {
                    for cls in &thunk.referenced_classes {
                        register_inline_class(cls, by_ptr, by_name);
                    }
                    for (_, declaring, m) in thunk.methods_by_cp.values() {
                        let decl_owner = register_inline_class_owner(declaring, by_ptr, by_name);
                        methods_by_ptr
                            .entry(Arc::as_ptr(m) as usize)
                            .or_insert_with(|| m.clone());
                        if depth + 1 < max_depth
                            && visited_methods.len() < max_methods
                            && visited_methods.insert(cache_key(m))
                        {
                            worklist.push_back((decl_owner, m.clone(), depth + 2));
                        }
                    }
                }
            } else {
                if !can_inline_mh_thunk_target(ctx, root_class, &target_owner.class, &target_method)
                {
                    return;
                }
                register_inline_owner(&target_owner, by_ptr, by_name);
            }
            methods_by_ptr
                .entry(Arc::as_ptr(&target_method) as usize)
                .or_insert_with(|| target_method.clone());
            indy_sites.insert(
                (Arc::as_ptr(cur_method) as usize, bci),
                PreloadedIndySite::DirectCall {
                    target_owner: target_owner.clone(),
                    target_method: target_method.clone(),
                    has_receiver_null_check,
                },
            );
            if depth < max_depth
                && visited_methods.len() < max_methods
                && visited_methods.insert(cache_key(&target_method))
            {
                worklist.push_back((target_owner, target_method, depth + 1));
            }
        }
    }
}

/// Builds a [`VmInlineProvider`] specifically for compiling a standalone synthetic
/// `MethodHandle`/`LambdaForm` thunk, preloading its pre-resolved targets and 1-hop callees.
#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "preloads pre-resolved thunk references and bounded transitive callees for immediate JIT compilation"
)]
pub(in crate::jit) async fn preload_mh_thunk_provider<'a>(
    vm: &'a VM,
    compiler: &'a Compiler,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
    root_compile_id: u64,
) -> VmInlineProvider<'a> {
    const MAX_DEPTH: usize = 5;
    const MAX_METHODS: usize = 64;

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    let mut methods_by_ptr = ahash::AHashMap::default();
    let indy_sites = ahash::AHashMap::default();
    let speculative_by_site = ahash::AHashMap::default();
    let megamorphic_sites = ahash::AHashSet::default();
    let partial_megamorphic_sites = ahash::AHashSet::default();
    let stabilized_loop_callees = ahash::AHashSet::default();

    by_ptr.insert(Arc::as_ptr(root_owner) as usize, root_owner.clone());
    register_inline_class(&root_owner.class, &mut by_ptr, &mut by_name);
    methods_by_ptr.insert(Arc::as_ptr(root_method) as usize, root_method.clone());

    let mut visited_methods = ahash::AHashSet::default();
    visited_methods.insert(cache_key(root_method));
    let mut worklist: VecDeque<(Arc<crate::fast_jit::CompiledClassOwner>, Arc<Method>, usize)> =
        VecDeque::new();

    if let Some(thunk) = &root_owner.mh_thunk {
        for cls in &thunk.referenced_classes {
            register_inline_class(cls, &mut by_ptr, &mut by_name);
        }
        for (_, declaring, method) in thunk.methods_by_cp.values() {
            let decl_owner = register_inline_class_owner(declaring, &mut by_ptr, &mut by_name);
            methods_by_ptr
                .entry(Arc::as_ptr(method) as usize)
                .or_insert_with(|| method.clone());
            if visited_methods.len() < MAX_METHODS && visited_methods.insert(cache_key(method)) {
                worklist.push_back((decl_owner, method.clone(), 1));
            }
        }
    }

    while let Some((cur_owner, cur_method, depth)) = worklist.pop_front() {
        methods_by_ptr
            .entry(Arc::as_ptr(&cur_method) as usize)
            .or_insert_with(|| cur_method.clone());
        if depth >= MAX_DEPTH {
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
        let hot_mask = preload_hot_mask(instructions);
        for (ins_idx, ins) in instructions.iter().enumerate() {
            if !hot_mask.get(ins_idx).copied().unwrap_or(false) {
                continue;
            }
            let (class_index, method_nat, is_interface) = match ins {
                ristretto_classfile::attributes::Instruction::Invokestatic(i)
                | ristretto_classfile::attributes::Instruction::Invokespecial(i)
                | ristretto_classfile::attributes::Instruction::Invokevirtual(i) => {
                    if let Some(ristretto_classfile::Constant::MethodRef {
                        class_index,
                        name_and_type_index,
                    }) = cp.get(*i)
                    {
                        (*class_index, Some(*name_and_type_index), false)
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
                        (*class_index, Some(*name_and_type_index), true)
                    } else {
                        continue;
                    }
                }
                ristretto_classfile::attributes::Instruction::Getfield(i)
                | ristretto_classfile::attributes::Instruction::Putfield(i)
                | ristretto_classfile::attributes::Instruction::Getstatic(i)
                | ristretto_classfile::attributes::Instruction::Putstatic(i) => {
                    if let Some(ristretto_classfile::Constant::FieldRef { class_index, .. }) =
                        cp.get(*i)
                    {
                        (*class_index, None, false)
                    } else {
                        continue;
                    }
                }
                ristretto_classfile::attributes::Instruction::New(i)
                | ristretto_classfile::attributes::Instruction::Checkcast(i)
                | ristretto_classfile::attributes::Instruction::Instanceof(i) => (*i, None, false),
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
                    let cha = compiler.cha.read();
                    cha.find_linked_class(target_str.as_ref(), |c| {
                        compatible_inline_loader(&cur_owner.class, c) || is_bootstrap_loader(c)
                    })
                };
                if let Some(loaded) = loaded_opt {
                    register_inline_class(&loaded, &mut by_ptr, &mut by_name);
                    loaded
                } else {
                    continue;
                }
            };
            if let Some(nat_idx) = method_nat
                && let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(nat_idx)
                && let (Ok(mname), Ok(mdesc)) =
                    (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
            {
                let resolved = if is_interface {
                    target_class
                        .resolve_interface_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                } else {
                    target_class.resolve_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                };
                if let Ok(resolved) = resolved
                    && visited_methods.len() < MAX_METHODS
                    && visited_methods.insert(cache_key(&resolved.method))
                {
                    let decl_owner = register_inline_class_owner(
                        &resolved.declaring_class,
                        &mut by_ptr,
                        &mut by_name,
                    );
                    worklist.push_back((decl_owner, resolved.method, depth + 1));
                }
            }
        }
    }

    let ctx = InlineContext::from_vm(vm);
    let object_array_type_id = vm.cached_object_array_type_id();
    VmInlineProvider {
        ctx,
        allow_inlining: !ctx.can_redefine_classes,
        is_tier2: false,
        wide_inline_budget: !cfg!(target_family = "wasm"),
        is_mega_specialized: false,
        mega_profile_threshold: Some(
            ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD,
        ),
        root_class: root_owner.class.clone(),
        root_method_key: cache_key(root_method),
        root_compile_id,
        root_is_clinit_ptr: None,
        by_ptr,
        by_name,
        methods_by_ptr,
        indy_sites,
        speculative_by_site,
        megamorphic_sites,
        partial_megamorphic_sites,
        stabilized_loop_callees,
        has_bundled_mega_callee: false,
        object_array_type_id,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    }
}

/// Megamorphic re-optimization phase for [`build_sync_inline_provider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::jit) enum MegaReoptMode {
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
pub(in crate::jit) fn build_sync_inline_provider<'a>(
    ctx: InlineContext<'a>,
    compiler: &'a Compiler,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
    old_fn: Option<&ristretto_jit::fast::FastFunction>,
    root_compile_id: u64,
    mega_mode: MegaReoptMode,
) -> VmInlineProvider<'a> {
    let is_tier2 = old_fn.is_some();
    let root_has_loop = root_method
        .code()
        .iter()
        .any(|ins| ins.branch_offsets().any(|off| off <= 0));
    let preload_max_depth: usize = if is_tier2 || root_has_loop || cfg!(target_family = "wasm") {
        12
    } else {
        8
    };
    let preload_max_methods: usize = if root_has_loop {
        if cfg!(target_family = "wasm") {
            4096
        } else {
            256
        }
    } else if cfg!(target_family = "wasm") {
        192
    } else {
        96
    };

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    let mut methods_by_ptr = ahash::AHashMap::default();
    let mut indy_sites = ahash::AHashMap::default();
    let mut speculative_by_site = ahash::AHashMap::default();
    let mut megamorphic_sites = ahash::AHashSet::default();
    let mut partial_megamorphic_sites = ahash::AHashSet::default();
    let mut stabilized_loop_callees = ahash::AHashSet::default();
    let mut used_mega_profile = false;
    let mut has_bundled_mega_callee = false;
    register_inline_owner(root_owner, &mut by_ptr, &mut by_name);
    methods_by_ptr.insert(Arc::as_ptr(root_method) as usize, root_method.clone());

    {
        let mut visited_methods = ahash::AHashSet::default();
        visited_methods.insert(cache_key(root_method));
        let mut worklist = VecDeque::from([(root_owner.clone(), root_method.clone(), 0usize)]);

        while let Some((cur_owner, cur_method, depth)) = worklist.pop_front() {
            methods_by_ptr
                .entry(Arc::as_ptr(&cur_method) as usize)
                .or_insert_with(|| cur_method.clone());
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
            let hot_mask = preload_hot_mask(instructions);
            for (ins_idx, (bci, ins)) in
                ristretto_classfile::attributes::Instruction::with_offsets(instructions).enumerate()
            {
                let is_hot = hot_mask.get(ins_idx).copied().unwrap_or(false);
                let (class_index, method_nat, invoke_cp, is_virtual, is_interface) = match ins {
                    ristretto_classfile::attributes::Instruction::Invokestatic(i)
                    | ristretto_classfile::attributes::Instruction::Invokespecial(i)
                        if is_hot =>
                    {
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
                    ristretto_classfile::attributes::Instruction::Invokevirtual(i) if is_hot => {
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
                    ristretto_classfile::attributes::Instruction::Invokeinterface(i, _)
                        if is_hot =>
                    {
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
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            if matches!(
                                ins,
                                ristretto_classfile::attributes::Instruction::Getfield(_)
                                    | ristretto_classfile::attributes::Instruction::Getstatic(_)
                            ) {
                                preload_sync_field_array_class(
                                    compiler,
                                    cp,
                                    *name_and_type_index,
                                    &cur_owner.class,
                                    &mut by_ptr,
                                    &mut by_name,
                                );
                            }
                            (*class_index, None, 0, false, false)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::Anewarray(i) => {
                        if let Ok(comp_name) = cp.try_get_class(*i) {
                            let comp_str = comp_name.to_str_lossy();
                            let arr_name = if comp_str.starts_with('[') {
                                format!("[{comp_str}")
                            } else {
                                format!("[L{comp_str};")
                            };
                            preload_sync_class_if_linked(
                                compiler,
                                &cur_owner.class,
                                &arr_name,
                                &mut by_ptr,
                                &mut by_name,
                            );
                        }
                        (*i, None, 0, false, false)
                    }
                    ristretto_classfile::attributes::Instruction::Invokedynamic(_) if is_hot => {
                        preload_recorded_indy_site(
                            &ctx,
                            compiler,
                            &root_owner.class,
                            &cur_owner,
                            &cur_method,
                            bci,
                            depth,
                            preload_max_depth,
                            preload_max_methods,
                            &mut by_ptr,
                            &mut by_name,
                            &mut methods_by_ptr,
                            &mut indy_sites,
                            &mut visited_methods,
                            &mut worklist,
                        );
                        continue;
                    }
                    ristretto_classfile::attributes::Instruction::New(i)
                    | ristretto_classfile::attributes::Instruction::Checkcast(i)
                    | ristretto_classfile::attributes::Instruction::Instanceof(i) => {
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
                        let cha = compiler.cha.read();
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
                            &root_owner.class,
                            cache_key(root_method),
                            root_compile_id,
                            &cur_owner,
                            &cur_method,
                            old_fn,
                            is_tier2,
                            mega_mode != MegaReoptMode::Reprofile,
                            root_has_loop,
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
                            &mut stabilized_loop_callees,
                            &mut used_mega_profile,
                            &mut has_bundled_mega_callee,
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

    for specs in speculative_by_site.values() {
        for spec in specs {
            methods_by_ptr
                .entry(Arc::as_ptr(&spec.method) as usize)
                .or_insert_with(|| spec.method.clone());
        }
    }

    // One-hop constant-pool class closure: guarantee that every already-linked class directly
    // referenced by any preloaded or speculative target class (e.g. outer enclosing classes for
    // synthetic `access$NNN` field accessors or helper value classes reached near the BFS depth
    // boundary) is present in `by_name` so `with_direct_callee` never misses trivial inlines.
    {
        let initial_owners: Vec<Arc<crate::fast_jit::CompiledClassOwner>> =
            by_ptr.values().cloned().collect();
        let mut extra_classes: Vec<Arc<Class>> = Vec::new();
        {
            let cha = compiler.cha.read();
            let mut seen_extra = ahash::AHashSet::default();
            for owner in &initial_owners {
                let cp = &owner.class_file.constant_pool;
                for constant in cp {
                    if let ristretto_classfile::Constant::Class(name_idx) = constant
                        && let Ok(name) = cp.try_get_utf8(*name_idx)
                    {
                        let name_str = name.to_str_lossy();
                        if !name_str.starts_with('[')
                            && !by_name.contains_key(name_str.as_ref())
                            && seen_extra.insert(name_str.to_string())
                            && let Some(loaded) = cha.find_linked_class(name_str.as_ref(), |c| {
                                compatible_inline_loader(&owner.class, c)
                            })
                        {
                            extra_classes.push(loaded);
                        }
                    }
                }
            }
        }
        for loaded in extra_classes {
            register_inline_class(&loaded, &mut by_ptr, &mut by_name);
        }
    }

    let mega_profile_threshold = if mega_mode == MegaReoptMode::Reprofile {
        Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_REPROFILE_THRESHOLD)
    } else if has_bundled_mega_callee {
        if cfg!(target_family = "wasm") {
            old_fn
                .is_some_and(|f| f.tier() < 4)
                .then_some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_WASM_PHASE_SHIFT_THRESHOLD)
        } else {
            None
        }
    } else if used_mega_profile {
        if mega_mode == MegaReoptMode::Final {
            None
        } else if cfg!(target_family = "wasm") {
            Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_WASM_EXPAND_THRESHOLD)
        } else {
            Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_RESPECIALIZE_THRESHOLD)
        }
    } else if cfg!(target_family = "wasm") {
        if method_has_non_throw_alloc(root_method) {
            None
        } else {
            Some(if root_has_loop {
                ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_WASM_THRESHOLD
            } else {
                ristretto_jit::fast::CallIcMega::MEGA_PROFILE_LOOPFREE_WASM_THRESHOLD
            })
        }
    } else {
        Some(ristretto_jit::fast::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD)
    };
    let object_array_type_id = {
        let obj_arr = {
            let cha = compiler.cha.read();
            cha.find_linked_class("[Ljava/lang/Object;", |_| true)
        };
        if let Some(c) = obj_arr {
            register_inline_class(&c, &mut by_ptr, &mut by_name);
            c.gc_type_id(ctx.gc).ok().unwrap_or(0)
        } else {
            0
        }
    };
    VmInlineProvider {
        ctx,
        allow_inlining: !ctx.can_redefine_classes,
        is_tier2,
        wide_inline_budget: is_tier2,
        is_mega_specialized: used_mega_profile,
        mega_profile_threshold,
        root_class: root_owner.class.clone(),
        root_method_key: cache_key(root_method),
        root_compile_id,
        root_is_clinit_ptr: (root_method.name() == "<clinit>")
            .then_some(Arc::as_ptr(root_owner) as usize),
        by_ptr,
        by_name,
        methods_by_ptr,
        indy_sites,
        speculative_by_site,
        megamorphic_sites,
        partial_megamorphic_sites,
        stabilized_loop_callees,
        has_bundled_mega_callee,
        object_array_type_id,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    }
}
