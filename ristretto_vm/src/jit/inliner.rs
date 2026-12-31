mod preload;
#[cfg(test)]
mod tests;

#[cfg(not(target_family = "wasm"))]
pub(super) use preload::preload_mh_thunk_provider;
pub(super) use preload::{MegaReoptMode, build_sync_inline_provider, preload_inline_provider};

use super::policy::can_redefine_classes;
use super::{Compiler, cha};
use crate::VM;
use crate::intrinsic_methods::MethodRegistry;
use preload::{
    can_inline_mh_thunk_target, can_inline_target_method, compatible_inline_loader,
    has_trivial_init_chain, is_resolved_method_accessible_for_inline, same_class_loader,
    same_verified_nest,
};
use ristretto_classloader::{Class, Method};
use ristretto_gc::GarbageCollector;
use std::sync::Arc;

/// Borrowed read-only VM subsystems needed during JIT inlining without holding an `Arc<VM>`.
#[derive(Clone, Copy)]
pub(super) struct InlineContext<'a> {
    pub(super) compiler: Option<&'a Compiler>,
    pub(super) gc: &'a GarbageCollector,
    pub(super) string_pool: Option<&'a crate::string_pool::StringPool>,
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
            string_pool: Some(vm.string_pool()),
            method_registry: vm.method_registry(),
            reg_vm_cache: vm.reg_vm_cache(),
            verify_mode: vm.configuration().verify_mode(),
            finalization_enabled: ristretto_types::VM::finalization_enabled(vm),
            can_redefine_classes: can_redefine_classes(vm),
        }
    }
}

fn is_bootstrap_loader_class(class: &Class) -> bool {
    match class.class_loader() {
        Ok(None) => true,
        Ok(Some(loader)) => {
            loader.loader_type() == Some(ristretto_classloader::ClassLoaderType::Bootstrap)
        }
        Err(_) => false,
    }
}

pub(super) fn resolve_bootstrap_string_layout(
    cha: &parking_lot::RwLock<cha::ChaRegistry>,
    gc: &GarbageCollector,
) -> Option<ristretto_jit::fast::StringLayout> {
    let cls = cha
        .read()
        .find_linked_class("java/lang/String", is_bootstrap_loader_class)?;
    if !matches!(cls.is_initialized(), Ok(true)) {
        return None;
    }
    let type_id = cls.gc_type_id(gc).ok()?;
    if type_id == 0 {
        return None;
    }
    let layout = cls.instance_layout().ok()?;
    let mut value_off = None;
    let mut coder_off = None;
    let mut hash_off = None;
    let mut hash_is_zero_off = None;
    for (field, &byte_offset) in layout.fields.iter().zip(layout.slot_offsets.iter()) {
        match field.name() {
            "value" => value_off = Some(byte_offset),
            "coder" => coder_off = Some(byte_offset),
            "hash" => hash_off = Some(byte_offset),
            "hashIsZero" => hash_is_zero_off = Some(byte_offset),
            _ => {}
        }
    }
    let ristretto_classloader::Value::Int(compact_v) = cls.static_value("COMPACT_STRINGS").ok()?
    else {
        return None;
    };
    Some(ristretto_jit::fast::StringLayout {
        type_id,
        alloc_size: layout.instance_size,
        value_offset: value_off?,
        coder_offset: coder_off?,
        hash_offset: hash_off?,
        hash_is_zero_offset: hash_is_zero_off?,
        compact_strings: compact_v != 0,
    })
}

pub(super) fn resolve_bootstrap_integer_layout(
    cha: &parking_lot::RwLock<cha::ChaRegistry>,
    gc: &GarbageCollector,
) -> Option<ristretto_jit::fast::IntegerLayout> {
    let (int_cls, cache_cls) = {
        let guard = cha.read();
        (
            guard.find_linked_class("java/lang/Integer", is_bootstrap_loader_class)?,
            guard.find_linked_class("java/lang/Integer$IntegerCache", is_bootstrap_loader_class)?,
        )
    };
    if !matches!(int_cls.is_initialized(), Ok(true))
        || !matches!(cache_cls.is_initialized(), Ok(true))
    {
        return None;
    }
    let type_id = int_cls.gc_type_id(gc).ok()?;
    if type_id == 0 {
        return None;
    }
    let layout = int_cls.instance_layout().ok()?;
    if (layout.instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
        return None;
    }
    let (_, &value_offset) = layout
        .fields
        .iter()
        .zip(layout.slot_offsets.iter())
        .find(|(f, _)| f.name() == "value")?;
    let (
        ristretto_classloader::Value::Int(cache_low),
        ristretto_classloader::Value::Int(cache_high),
        ristretto_classloader::Value::Object(Some(cache_arr)),
    ) = (
        cache_cls.static_value("low").ok()?,
        cache_cls.static_value("high").ok()?,
        cache_cls.static_value("cache").ok()?,
    )
    else {
        return None;
    };
    let cache_ptr = cache_arr.header_ptr() as usize;
    let span = i64::from(cache_high) - i64::from(cache_low);
    if cache_ptr == 0
        || span < 0
        || !usize::try_from(span).is_ok_and(|s| s < cache_arr.array_length())
    {
        return None;
    }
    Some(ristretto_jit::fast::IntegerLayout {
        type_id,
        alloc_size: layout.instance_size,
        value_offset,
        cache_low,
        cache_high,
        cache_array_ptr: cache_ptr,
    })
}

pub(super) fn resolve_bootstrap_reference_referent_offset(
    cha: &parking_lot::RwLock<cha::ChaRegistry>,
) -> Option<u32> {
    let ref_cls = cha
        .read()
        .find_linked_class("java/lang/ref/Reference", is_bootstrap_loader_class)?;
    let layout = ref_cls.instance_layout().ok()?;
    layout
        .fields
        .iter()
        .zip(layout.slot_offsets.iter())
        .find(|(f, _)| f.name() == "referent")
        .map(|(_, &offset)| offset)
}

pub(super) fn resolve_bootstrap_memory_session_layout(
    cha: &parking_lot::RwLock<cha::ChaRegistry>,
) -> Option<(u32, u32)> {
    let cls = cha.read().find_linked_class(
        "jdk/internal/foreign/MemorySessionImpl",
        is_bootstrap_loader_class,
    )?;
    let layout = cls.instance_layout().ok()?;
    let mut owner_off = None;
    let mut state_off = None;
    for (field, &offset) in layout.fields.iter().zip(layout.slot_offsets.iter()) {
        if field.name() == "owner"
            && matches!(
                field.field_type(),
                ristretto_classfile::FieldType::Object(_)
            )
        {
            owner_off = Some(offset);
        } else if field.name() == "state"
            && matches!(
                field.field_type(),
                ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Int)
            )
        {
            state_off = Some(offset);
        }
    }
    Some((owner_off?, state_off?))
}

struct SpeculativeTarget {
    expected_type_id: u32,
    declaring_owner: Arc<crate::fast_jit::CompiledClassOwner>,
    method: Arc<Method>,
}

enum PreloadedIndySite {
    Construct {
        target_owner: Arc<crate::fast_jit::CompiledClassOwner>,
        ctor_method: Arc<Method>,
    },
    ConstantObject {
        type_id: u32,
        encoded_ptr: u64,
        object: ristretto_classloader::ClassHeapValue,
    },
    DirectCall {
        target_owner: Arc<crate::fast_jit::CompiledClassOwner>,
        target_method: Arc<Method>,
        has_receiver_null_check: bool,
    },
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "inline provider carries independent tier, specialization, and bundle metadata flags"
)]
pub(super) struct VmInlineProvider<'a> {
    pub(super) ctx: InlineContext<'a>,
    allow_inlining: bool,
    is_tier2: bool,
    wide_inline_budget: bool,
    is_mega_specialized: bool,
    mega_profile_threshold: Option<u32>,
    /// Root class owning the compiled method (determines safe loader-lifetime compatibility when
    /// JDK higher-order methods like `Arrays.setAll` are inlined into application callers).
    root_class: Arc<Class>,
    /// `cache_key` of the root method being compiled (recorded as CHA dependency owner).
    root_method_key: usize,
    /// Unique CHA compilation token for this compilation attempt (`ChaRegistry::begin_compile`).
    root_compile_id: u64,
    /// Pointer to the root `CompiledClassOwner` when compiling `<clinit>`, allowing the class
    /// initializer to fold writes to its own `static final` primitive fields while `BeingInitialized`.
    root_is_clinit_ptr: Option<usize>,
    pub(super) by_ptr: ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
    methods_by_ptr: ahash::AHashMap<usize, Arc<Method>>,
    /// Preloaded frozen `ConstantCallSite` `invokedynamic` targets keyed by `(method_ptr, bci)`.
    indy_sites: ahash::AHashMap<(usize, usize), PreloadedIndySite>,
    /// Profile-guided monomorphic/bimorphic/trimorphic (or Top-K partial megamorphic) concrete
    /// targets keyed by `(caller_owner_ptr, cp_index, bci)`.
    speculative_by_site: ahash::AHashMap<(usize, u16, usize), Vec<SpeculativeTarget>>,
    /// Profiled megamorphic virtual/interface call sites `(caller_owner_ptr, bci)` so Tier-2
    /// checks `CallIc::mega_ptr` on the very first branch.
    megamorphic_sites: ahash::AHashSet<(usize, usize)>,
    /// Subset of `megamorphic_sites` that also carry frequency-ordered Top-K guarded targets.
    partial_megamorphic_sites: ahash::AHashSet<(usize, usize)>,
    /// Stabilized Tier-4 looping callee `method_ptr`s eligible to bundle inside a looping caller.
    stabilized_loop_callees: ahash::AHashSet<usize>,
    /// Whether this compilation unit preloaded a stabilized Tier-4 megamorphic inner loop callee.
    has_bundled_mega_callee: bool,
    /// Cached GC `type_id` of `[Ljava/lang/Object;` (or `0` if not yet linked).
    object_array_type_id: u32,
    /// Deferred `(unloadable_class_ptr, unrooted_chv, live_obj)` registrations buffered during
    /// compilation and committed to `Compiler::unloadable_ic_refs` only when the compiled function
    /// is published under an unchanged generation. Keeping `live_obj` pinned across compilation
    /// ensures embedded constant raw pointers remain valid until publication commits or discards.
    pending_unloadable_ic_refs: std::sync::Mutex<
        Vec<(
            usize,
            ristretto_classloader::ClassHeapValue,
            ristretto_classloader::GcObject,
        )>,
    >,
}

impl VmInlineProvider<'_> {
    /// Resolves and validates accessibility for an `invokevirtual` / `invokeinterface` constant
    /// pool entry, returning `(caller_class, referenced_class, resolved_method, is_iface_call)`.
    fn resolve_virtual_or_iface_callsite(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
    ) -> Option<(
        &Arc<Class>,
        &Arc<Class>,
        ristretto_classloader::ResolvedMethod,
        bool,
    )> {
        if !matches!(
            invoke_kind,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL | ristretto_jit::fast::FAST_INVOKE_INTERFACE
        ) {
            return None;
        }
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let is_iface_call = invoke_kind == ristretto_jit::fast::FAST_INVOKE_INTERFACE;
        if let Some(thunk) = &caller_owner.mh_thunk
            && let Some((referenced_class, declaring_class, method)) =
                thunk.methods_by_cp.get(&cp_index)
        {
            if referenced_class.is_array() || (is_iface_call != referenced_class.is_interface()) {
                return None;
            }
            return Some((
                &caller_owner.class,
                referenced_class,
                ristretto_classloader::ResolvedMethod {
                    declaring_class: declaring_class.clone(),
                    method: method.clone(),
                },
                is_iface_call,
            ));
        }
        let cp = &caller_owner.class_file.constant_pool;
        let (class_idx, nat_idx) = match cp.get(cp_index) {
            Some(ristretto_classfile::Constant::MethodRef {
                class_index,
                name_and_type_index,
            }) if !is_iface_call => (*class_index, *name_and_type_index),
            Some(ristretto_classfile::Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            }) if is_iface_call => (*class_index, *name_and_type_index),
            _ => return None,
        };
        let target_class_name = cp.try_get_class(class_idx).ok()?;
        let (name_idx, desc_idx) = cp.try_get_name_and_type(nat_idx).ok()?;
        let method_name = cp.try_get_utf8(*name_idx).ok()?;
        let descriptor = cp.try_get_utf8(*desc_idx).ok()?;
        let caller_class = &caller_owner.class;
        let referenced_owner = self
            .by_name
            .get(target_class_name.to_str_lossy().as_ref())?;
        let referenced_class = &referenced_owner.class;
        if referenced_class.is_array()
            || (is_iface_call != referenced_class.is_interface())
            || !compatible_inline_loader(caller_class, referenced_class)
        {
            return None;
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
            return None;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = referenced_class.module_name().ok().flatten();
        let is_public_java_base = target_mod.as_deref() == Some("java.base")
            && referenced_class.name().starts_with("java/");
        if caller_mod.is_some()
            && target_mod.is_some()
            && caller_mod != target_mod
            && !is_public_java_base
        {
            return None;
        }
        if !same_class_loader(caller_class, referenced_class)
            && target_mod.as_deref() != Some("java.base")
        {
            return None;
        }
        let method_name_str = method_name.to_str_lossy();
        let descriptor_str = descriptor.to_str_lossy();
        let resolved = if is_iface_call {
            referenced_class
                .resolve_interface_method(&method_name_str, &descriptor_str)
                .ok()?
        } else {
            referenced_class
                .resolve_method(&method_name_str, &descriptor_str)
                .ok()?
        };
        if !is_resolved_method_accessible_for_inline(
            caller_class,
            referenced_class,
            &resolved.declaring_class,
            &resolved.method,
        ) {
            return None;
        }
        Some((caller_class, referenced_class, resolved, is_iface_call))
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
        if let Some(thunk) = &caller_owner.mh_thunk
            && let Some((referenced_class, declaring_class, method)) =
                thunk.methods_by_cp.get(&cp_index)
        {
            let resolved = ristretto_classloader::ResolvedMethod {
                declaring_class: declaring_class.clone(),
                method: method.clone(),
            };
            let (target, callee_kind) = match invoke_kind {
                ristretto_jit::fast::FAST_INVOKE_STATIC => {
                    if !resolved.method.is_static()
                        || !matches!(resolved.declaring_class.is_initialized(), Ok(true))
                    {
                        return false;
                    }
                    (resolved, ristretto_jit::fast::InlineCalleeKind::Direct)
                }
                ristretto_jit::fast::FAST_INVOKE_SPECIAL => {
                    if resolved.method.is_static() || resolved.method.is_abstract() {
                        return false;
                    }
                    (resolved, ristretto_jit::fast::InlineCalleeKind::Direct)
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
                        let Ok(selected) = referenced_class.select_concrete_method(&resolved)
                        else {
                            return false;
                        };
                        (selected, ristretto_jit::fast::InlineCalleeKind::Direct)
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
            let m = &target.method;
            if !can_inline_mh_thunk_target(&self.ctx, &self.root_class, declaring, m) {
                return false;
            }
            let Some(declaring_owner) = self.owner_for_class(declaring) else {
                return false;
            };
            let declaring_ptr = Arc::as_ptr(declaring_owner) as usize;
            let method_ptr = Arc::as_ptr(m) as usize;
            let owner: Option<Arc<dyn std::any::Any + Send + Sync>> =
                Some(Arc::new((declaring_owner.clone(), m.clone())));
            f(
                &declaring_owner.class_file,
                m.definition(),
                declaring_ptr,
                method_ptr,
                callee_kind,
                owner,
            );
            return true;
        }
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
        let is_public_java_base = target_mod.as_deref() == Some("java.base")
            && referenced_class.name().starts_with("java/");
        if caller_mod.is_some()
            && target_mod.is_some()
            && caller_mod != target_mod
            && !is_public_java_base
        {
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
                    let Ok(selected) = referenced_class.select_concrete_method(&resolved) else {
                        return false;
                    };
                    (selected, ristretto_jit::fast::InlineCalleeKind::Direct)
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
        if !can_inline_target_method(&self.ctx, &self.root_class, caller_class, declaring, method) {
            return false;
        }

        let Some(declaring_owner) = self.owner_for_class(declaring) else {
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
        let limit: usize = if cfg!(target_family = "wasm") {
            384
        } else {
            48
        };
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

    fn with_tids_callees(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
        receiver_tids: &[u32],
        f: &mut ristretto_jit::fast::SpeculativeCalleeCallback<'_>,
    ) -> usize {
        if !self.allow_inlining || receiver_tids.is_empty() {
            return 0;
        }
        let Some((caller_class, referenced_class, resolved, is_iface_call)) =
            self.resolve_virtual_or_iface_callsite(caller_class_ptr, invoke_kind, cp_index)
        else {
            return 0;
        };
        let mut count = 0usize;
        for &tid in receiver_tids {
            let Some(recv_cls) = cha::class_for_type_id(self.ctx.gc, tid) else {
                continue;
            };
            if !recv_cls.is_linked()
                || recv_cls.is_interface()
                || recv_cls.is_array()
                || recv_cls
                    .class_file()
                    .access_flags
                    .contains(ristretto_classfile::ClassAccessFlags::ABSTRACT)
                || !cha::is_class_assignable_to(&recv_cls, referenced_class)
            {
                continue;
            }
            let Ok(selected) = recv_cls.select_concrete_method(&resolved) else {
                continue;
            };
            if is_iface_call && !selected.method.is_public() {
                continue;
            }
            if !can_inline_target_method(
                &self.ctx,
                &self.root_class,
                caller_class,
                &selected.declaring_class,
                &selected.method,
            ) {
                continue;
            }
            let Some(declaring_owner) = self.owner_for_class(&selected.declaring_class) else {
                continue;
            };
            let declaring_ptr = Arc::as_ptr(declaring_owner) as usize;
            let method_ptr = Arc::as_ptr(&selected.method) as usize;
            let owner: Option<Arc<dyn std::any::Any + Send + Sync>> =
                Some(Arc::new((declaring_owner.clone(), selected.method.clone())));
            f(
                tid,
                &declaring_owner.class_file,
                selected.method.definition(),
                declaring_ptr,
                method_ptr,
                owner,
            );
            count += 1;
        }
        count
    }

    fn cha_dominant_target(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
        observed_candidates: &[(usize, usize, usize)],
    ) -> Option<(usize, usize, Vec<u32>)> {
        if !self.allow_inlining
            || !self.is_tier2
            || self.ctx.can_redefine_classes
            || observed_candidates.is_empty()
        {
            return None;
        }
        let compiler = self.ctx.compiler?;
        let (caller_class, referenced_class, resolved, is_iface_call) =
            self.resolve_virtual_or_iface_callsite(caller_class_ptr, invoke_kind, cp_index)?;

        let total_obs: usize = observed_candidates.iter().map(|&(_, _, cnt)| cnt).sum();
        let accept = |dom: &ristretto_classloader::ResolvedMethod, excluded_len: usize| -> bool {
            let Some(dom_owner) = self.by_name.get(dom.declaring_class.name()) else {
                return false;
            };
            if !Arc::ptr_eq(&dom_owner.class, &dom.declaring_class) {
                return false;
            }
            let dom_cls_ptr = Arc::as_ptr(dom_owner) as usize;
            let dom_method_ptr = Arc::as_ptr(&dom.method) as usize;
            observed_candidates.iter().any(|&(c, m, obs_count)| {
                c == dom_cls_ptr
                    && m == dom_method_ptr
                    && obs_count >= 1
                    && (excluded_len <= total_obs || excluded_len == 1)
            })
        };

        let (dominant, excluded_classes) = if is_iface_call {
            compiler.cha_dominant_interface_target(
                referenced_class,
                &resolved,
                self.root_method_key,
                self.root_compile_id,
                accept,
            )?
        } else {
            compiler.cha_dominant_virtual_target(
                referenced_class,
                &resolved,
                self.root_method_key,
                self.root_compile_id,
                accept,
            )?
        };

        let dom_owner = self.by_name.get(dominant.declaring_class.name())?;
        if !Arc::ptr_eq(&dom_owner.class, &dominant.declaring_class) {
            return None;
        }
        let mut excluded_tids = Vec::with_capacity(excluded_classes.len());
        for excl_cls in &excluded_classes {
            if excl_cls.is_unloadable() && !same_class_loader(caller_class, excl_cls) {
                return None;
            }
            let tid = excl_cls.gc_type_id(self.ctx.gc).ok()?;
            if tid == 0 {
                return None;
            }
            excluded_tids.push(tid);
        }
        Some((
            Arc::as_ptr(dom_owner) as usize,
            Arc::as_ptr(&dominant.method) as usize,
            excluded_tids,
        ))
    }

    fn with_bundled_callee(
        &self,
        class_ptr: usize,
        method_ptr: usize,
        f: &mut ristretto_jit::fast::BundledCalleeCallback<'_>,
    ) -> bool {
        let Some(owner) = self.by_ptr.get(&class_ptr) else {
            return false;
        };
        if let Some(method) = self.methods_by_ptr.get(&method_ptr) {
            f(&owner.class_file, method.definition());
            return true;
        }
        if let Some(method) = owner
            .class
            .methods()
            .into_iter()
            .find(|m| Arc::as_ptr(m) as usize == method_ptr)
        {
            f(&owner.class_file, method.definition());
            return true;
        }
        false
    }

    fn is_stabilized_loop_callee(&self, _class_ptr: usize, method_ptr: usize) -> bool {
        self.stabilized_loop_callees.contains(&method_ptr)
    }

    fn has_bundled_mega_callee(&self) -> bool {
        self.has_bundled_mega_callee
    }

    fn is_tier2(&self) -> bool {
        self.is_tier2
    }

    fn use_wide_inline_budget(&self) -> bool {
        self.wide_inline_budget
    }

    fn is_mega_specialized(&self) -> bool {
        self.is_mega_specialized
    }

    fn mega_profile_threshold(&self) -> Option<u32> {
        self.mega_profile_threshold
    }

    fn resolve_indy_site(
        &self,
        caller_class_ptr: usize,
        caller_method_ptr: usize,
        bci: usize,
    ) -> Option<ristretto_jit::fast::ResolvedIndyTarget> {
        if !self.allow_inlining || !self.is_tier2 {
            return None;
        }
        match self.indy_sites.get(&(caller_method_ptr, bci))? {
            PreloadedIndySite::Construct {
                target_owner,
                ctor_method,
            } => {
                let alloc_info = self.build_resolved_alloc_info(&target_owner.class)?;
                let ctor_class_ptr = Arc::as_ptr(target_owner) as usize;
                let ctor_method_ptr = Arc::as_ptr(ctor_method) as usize;
                let owner: Option<Arc<dyn std::any::Any + Send + Sync>> =
                    Some(Arc::new((target_owner.clone(), ctor_method.clone())));
                Some(ristretto_jit::fast::ResolvedIndyTarget::Construct {
                    alloc_info,
                    ctor_class_ptr,
                    ctor_method_ptr,
                    owner,
                })
            }
            PreloadedIndySite::ConstantObject {
                type_id,
                encoded_ptr,
                object,
            } => {
                // Upgrade under `reference_processing_lock` to verify liveness and shade under
                // SATB before embedding a raw header pointer into compiled code.
                let Some(ristretto_classloader::Value::Object(Some(live_obj))) = object.to_value()
                else {
                    return None;
                };
                let unloadable_owner = self
                    .by_ptr
                    .get(&caller_class_ptr)
                    .filter(|o| o.class.is_unloadable())
                    .map(|o| &o.class)
                    .or_else(|| self.root_class.is_unloadable().then_some(&self.root_class));
                let owner: Option<Arc<dyn std::any::Any + Send + Sync>> = if let Some(ucls) =
                    unloadable_owner
                {
                    let unrooted = match object {
                        ristretto_classloader::ClassHeapValue::Unrooted { .. } => object.clone(),
                        ristretto_classloader::ClassHeapValue::Strong(_) => {
                            ristretto_classloader::ClassHeapValue::unrooted(
                                ristretto_classloader::Value::Object(Some(live_obj.clone())),
                            )
                        }
                    };
                    self.pending_unloadable_ic_refs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((Arc::as_ptr(ucls) as usize, unrooted, live_obj));
                    None
                } else {
                    Some(Arc::new(live_obj))
                };
                Some(ristretto_jit::fast::ResolvedIndyTarget::ConstantObject {
                    type_id: *type_id,
                    encoded_ptr: *encoded_ptr,
                    owner,
                })
            }
            PreloadedIndySite::DirectCall {
                target_owner,
                target_method,
                has_receiver_null_check,
            } => {
                let target_class_ptr = Arc::as_ptr(target_owner) as usize;
                let target_method_ptr = Arc::as_ptr(target_method) as usize;
                let owner: Option<Arc<dyn std::any::Any + Send + Sync>> =
                    Some(Arc::new((target_owner.clone(), target_method.clone())));
                Some(ristretto_jit::fast::ResolvedIndyTarget::DirectCall {
                    target_class_ptr,
                    target_method_ptr,
                    has_receiver_null_check: *has_receiver_null_check,
                    owner,
                })
            }
        }
    }

    fn with_indy_ctor(
        &self,
        ctor_class_ptr: usize,
        ctor_method_ptr: usize,
        f: &mut ristretto_jit::fast::InlineCalleeCallback<'_>,
    ) -> bool {
        if !self.allow_inlining || !self.is_tier2 {
            return false;
        }
        let Some(owner) = self.by_ptr.get(&ctor_class_ptr) else {
            return false;
        };
        let Some(method) = self.methods_by_ptr.get(&ctor_method_ptr) else {
            return false;
        };
        let retained: Option<Arc<dyn std::any::Any + Send + Sync>> =
            Some(Arc::new((owner.clone(), method.clone())));
        f(
            &owner.class_file,
            method.definition(),
            ctor_class_ptr,
            ctor_method_ptr,
            ristretto_jit::fast::InlineCalleeKind::Direct,
            retained,
        );
        true
    }

    fn with_indy_direct(
        &self,
        target_class_ptr: usize,
        target_method_ptr: usize,
        f: &mut ristretto_jit::fast::InlineCalleeCallback<'_>,
    ) -> bool {
        if !self.allow_inlining || !self.is_tier2 {
            return false;
        }
        let Some(owner) = self.by_ptr.get(&target_class_ptr) else {
            return false;
        };
        let Some(method) = self.methods_by_ptr.get(&target_method_ptr) else {
            return false;
        };
        let retained: Option<Arc<dyn std::any::Any + Send + Sync>> =
            Some(Arc::new((owner.clone(), method.clone())));
        f(
            &owner.class_file,
            method.definition(),
            target_class_ptr,
            target_method_ptr,
            ristretto_jit::fast::InlineCalleeKind::Direct,
            retained,
        );
        true
    }

    fn resolve_const_object(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<(usize, u32, Arc<dyn std::any::Any + Send + Sync>)> {
        let owner = self.by_ptr.get(&caller_class_ptr)?;
        let thunk = owner.mh_thunk.as_ref()?;
        let (chv, tid) = thunk.const_objects.get(&cp_index)?;
        // Upgrade under `reference_processing_lock` to verify liveness and shade under SATB
        // before embedding a raw header pointer into compiled code.
        let ristretto_classloader::Value::Object(Some(live_obj)) = chv.to_value()? else {
            return None;
        };
        let raw_ptr = live_obj.header_ptr() as usize;
        if raw_ptr == 0 {
            return None;
        }
        let unloadable_owner = if owner.class.is_unloadable() {
            Some(&owner.class)
        } else if self.root_class.is_unloadable() {
            Some(&self.root_class)
        } else {
            None
        };
        let retained: Arc<dyn std::any::Any + Send + Sync> = if let Some(ucls) = unloadable_owner {
            let unrooted = match chv {
                ristretto_classloader::ClassHeapValue::Unrooted { .. } => chv.clone(),
                ristretto_classloader::ClassHeapValue::Strong(_) => {
                    ristretto_classloader::ClassHeapValue::unrooted(
                        ristretto_classloader::Value::Object(Some(live_obj.clone())),
                    )
                }
            };
            self.pending_unloadable_ic_refs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((Arc::as_ptr(ucls) as usize, unrooted, live_obj));
            Arc::new(())
        } else {
            Arc::new(live_obj)
        };
        Some((raw_ptr, *tid, retained))
    }

    fn is_synthetic_thunk(&self, class_ptr: usize) -> bool {
        self.by_ptr
            .get(&class_ptr)
            .is_some_and(|o| o.mh_thunk.is_some())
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

    #[expect(
        clippy::too_many_lines,
        reason = "handles both synthetic MH thunk pre-resolved methods and normal constant-pool virtual devirtualization"
    )]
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
        if let Some(thunk) = &caller_owner.mh_thunk
            && let Some((referenced_class, declaring_class, method)) =
                thunk.methods_by_cp.get(&cp_index)
        {
            if referenced_class.is_array() || referenced_class.is_interface() || method.is_static()
            {
                return false;
            }
            if referenced_class
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::FINAL)
                || method
                    .access_flags()
                    .contains(ristretto_classfile::MethodAccessFlags::FINAL)
                || method.is_private()
            {
                return true;
            }
            if self.ctx.can_redefine_classes {
                return false;
            }
            let resolved = ristretto_classloader::ResolvedMethod {
                declaring_class: declaring_class.clone(),
                method: method.clone(),
            };
            return self
                .ctx
                .compiler
                .and_then(|c| {
                    c.cha_single_virtual_target(
                        referenced_class,
                        &resolved,
                        self.root_method_key,
                        self.root_compile_id,
                    )
                })
                .is_some();
        }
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

    fn is_statically_bound_self_call(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
    ) -> bool {
        if !self.allow_inlining || invoke_kind == ristretto_jit::fast::FAST_INVOKE_INTERFACE {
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
        if !Arc::ptr_eq(&resolved.declaring_class, &self.root_class)
            || super::cache_key(&resolved.method) != self.root_method_key
        {
            return false;
        }
        if !is_resolved_method_accessible_for_inline(
            caller_class,
            referenced_class,
            &resolved.declaring_class,
            &resolved.method,
        ) {
            return false;
        }
        match invoke_kind {
            ristretto_jit::fast::FAST_INVOKE_STATIC => {
                resolved.method.is_static()
                    && (Arc::ptr_eq(referenced_class, &self.root_class)
                        || matches!(referenced_class.is_initialized(), Ok(true)))
            }
            ristretto_jit::fast::FAST_INVOKE_SPECIAL => {
                !resolved.method.is_static() && resolved.method.name() != "<init>"
            }
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL => {
                !resolved.method.is_static()
                    && (referenced_class
                        .class_file()
                        .access_flags
                        .contains(ristretto_classfile::ClassAccessFlags::FINAL)
                        || resolved
                            .method
                            .access_flags()
                            .contains(ristretto_classfile::MethodAccessFlags::FINAL)
                        || resolved.method.is_private())
            }
            _ => false,
        }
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

    fn is_class_resolved_non_interface(&self, caller_class_ptr: usize, cp_index: u16) -> bool {
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        let caller_class = &caller_owner.class;
        let Ok(target_class_name) = caller_owner
            .class_file
            .constant_pool
            .try_get_class(cp_index)
        else {
            return false;
        };
        let target_str = target_class_name.to_str_lossy();
        if target_str.as_ref() == "java/lang/Object" {
            return true;
        }
        let Some(target) = self.by_name.get(target_str.as_ref()).map(|o| &o.class) else {
            return false;
        };
        if !target.is_linked()
            || target.is_interface()
            || !compatible_inline_loader(caller_class, target)
        {
            return false;
        }
        let same_pkg = caller_class.same_runtime_package(target).unwrap_or(false);
        let is_public = target
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC);
        if !is_public && !same_pkg {
            return false;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = target.module_name().ok().flatten();
        if caller_mod != target_mod {
            let std_java_base_exported = target_mod.as_deref() == Some("java.base")
                && is_public
                && (target.name().starts_with("java/lang/")
                    || target.name().starts_with("java/util/")
                    || target.name().starts_with("java/io/")
                    || target.name().starts_with("java/nio/"));
            if !std_java_base_exported {
                return false;
            }
        }
        true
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
        let is_final = flags.contains(ristretto_classfile::FieldAccessFlags::FINAL);
        let is_volatile = flags.contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
        let is_record = declaring_class.class_file().attributes.iter().any(|attr| {
            matches!(
                attr,
                ristretto_classfile::attributes::Attribute::Record { .. }
            )
        });
        let is_synthetic = flags.contains(ristretto_classfile::FieldAccessFlags::SYNTHETIC);
        Some(ristretto_jit::fast::ResolvedInstanceField {
            byte_offset,
            field_kind: crate::fast_jit::flat_kind_to_fast(flat_kind),
            is_volatile,
            is_final,
            // Only trust final fields across unknown calls when JLS/JDK forbids reflective
            // mutation (records, hidden classes, and synthetic outer/capture fields).
            trust_final: is_final
                && !is_volatile
                && (is_record || declaring_class.is_hidden() || is_synthetic),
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
        let target: &Arc<Class> = if let Some(thunk) = &caller_owner.mh_thunk
            && let Some(cls) = thunk.classes_by_cp.get(&cp_index)
        {
            cls
        } else {
            let target_class_name = caller_owner
                .class_file
                .constant_pool
                .try_get_class(cp_index)
                .ok()?;
            &self
                .by_name
                .get(target_class_name.to_str_lossy().as_ref())?
                .class
        };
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
        if let Some(thunk) = &caller_owner.mh_thunk
            && let Some(target) = thunk.classes_by_cp.get(&cp_index)
        {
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
            return self.build_resolved_alloc_info(target);
        }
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
        self.build_resolved_alloc_info(target)
    }

    fn resolve_anewarray_type_id(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<(u32, Option<Arc<dyn std::any::Any + Send + Sync>>)> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let caller_class = &caller_owner.class;
        let comp_name = caller_owner
            .class_file
            .constant_pool
            .try_get_class(cp_index)
            .ok()?;
        let comp_str = comp_name.to_str_lossy();
        let arr_name = if comp_str.as_ref() == "java/lang/Object" {
            "[Ljava/lang/Object;".to_owned()
        } else if comp_str.starts_with('[') {
            let elem = comp_str.trim_start_matches('[');
            if let Some(cls_name) = elem.strip_prefix('L').and_then(|s| s.strip_suffix(';'))
                && cls_name != "java/lang/Object"
            {
                let elem_cls = self.lookup_linked_class(caller_class, cls_name)?;
                if !Self::is_class_accessible_from(caller_class, &elem_cls) {
                    return None;
                }
            }
            format!("[{comp_str}")
        } else {
            let comp_cls = self.lookup_linked_class(caller_class, comp_str.as_ref())?;
            if !Self::is_class_accessible_from(caller_class, &comp_cls) {
                return None;
            }
            format!("[L{comp_str};")
        };
        let arr_cls = self.lookup_linked_class(caller_class, &arr_name)?;
        if !arr_cls.is_linked() || !arr_cls.is_array() {
            return None;
        }
        let tid = arr_cls.gc_type_id(self.ctx.gc).ok()?;
        (tid != 0).then(|| (tid, Some(arr_cls as Arc<dyn std::any::Any + Send + Sync>)))
    }

    fn resolve_exact_type_id(
        &self,
        caller_class_ptr: usize,
        descriptor: &str,
    ) -> Option<(u32, Option<Arc<dyn std::any::Any + Send + Sync>>)> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        let caller_class = &caller_owner.class;
        if let Some(name) = descriptor
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
        {
            // Inside a synthetic MH thunk, `caller_owner.class` and pre-resolved targets may live
            // in distinct class loaders without loading constraints, so binary names cannot
            // uniquely identify non-bootstrap classes. Restrict exact-type inference to verified
            // bootstrap `java/*` classes only.
            let cls = if caller_owner.mh_thunk.is_some() {
                if !name.starts_with("java/") {
                    return None;
                }
                let candidate = self.lookup_linked_class(caller_class, name)?;
                if !is_bootstrap_loader_class(&candidate) {
                    return None;
                }
                candidate
            } else {
                self.lookup_linked_class(caller_class, name)?
            };
            if !cls.is_linked()
                || cls.is_interface()
                || cls.is_array()
                || !cls
                    .class_file()
                    .access_flags
                    .contains(ristretto_classfile::ClassAccessFlags::FINAL)
            {
                return None;
            }
            let tid = cls.gc_type_id(self.ctx.gc).ok()?;
            return (tid != 0).then(|| (tid, Some(cls as Arc<dyn std::any::Any + Send + Sync>)));
        }
        if caller_owner.mh_thunk.is_some() {
            return None;
        }
        if let Some(comp_name) = descriptor
            .strip_prefix("[L")
            .and_then(|s| s.strip_suffix(';'))
        {
            let comp_cls = self.lookup_linked_class(caller_class, comp_name)?;
            if !comp_cls.is_linked()
                || comp_cls.is_interface()
                || comp_cls.is_array()
                || !comp_cls
                    .class_file()
                    .access_flags
                    .contains(ristretto_classfile::ClassAccessFlags::FINAL)
            {
                return None;
            }
            let arr_cls = self.lookup_linked_class(caller_class, descriptor)?;
            if !arr_cls.is_linked() || !arr_cls.is_array() {
                return None;
            }
            let tid = arr_cls.gc_type_id(self.ctx.gc).ok()?;
            return (tid != 0)
                .then(|| (tid, Some(arr_cls as Arc<dyn std::any::Any + Send + Sync>)));
        }
        if matches!(
            descriptor,
            "[[Z" | "[[B" | "[[C" | "[[S" | "[[I" | "[[J" | "[[F" | "[[D"
        ) {
            let arr_cls = self.lookup_linked_class(caller_class, descriptor)?;
            if !arr_cls.is_linked() || !arr_cls.is_array() {
                return None;
            }
            let tid = arr_cls.gc_type_id(self.ctx.gc).ok()?;
            return (tid != 0)
                .then(|| (tid, Some(arr_cls as Arc<dyn std::any::Any + Send + Sync>)));
        }
        None
    }

    fn resolve_final_array_component_type_id(&self, array_type_id: u32) -> Option<u32> {
        let arr_cls = cha::class_for_type_id(self.ctx.gc, array_type_id)?;
        if !arr_cls.is_array() {
            return None;
        }
        let arr_name = arr_cls.name();
        if arr_name.starts_with("[L") {
            let comp_name = arr_cls.array_component_type();
            let comp_cls = self.lookup_linked_class(&arr_cls, comp_name)?;
            if !comp_cls.is_linked()
                || comp_cls.is_interface()
                || comp_cls.is_array()
                || !comp_cls
                    .class_file()
                    .access_flags
                    .contains(ristretto_classfile::ClassAccessFlags::FINAL)
            {
                return None;
            }
            let tid = comp_cls.gc_type_id(self.ctx.gc).ok()?;
            return (tid != 0).then_some(tid);
        }
        if matches!(
            arr_name,
            "[[Z" | "[[B" | "[[C" | "[[S" | "[[I" | "[[J" | "[[F" | "[[D"
        ) {
            let comp_name = arr_cls.array_component_type();
            let comp_cls = self.lookup_linked_class(&arr_cls, comp_name)?;
            let tid = comp_cls.gc_type_id(self.ctx.gc).ok()?;
            return (tid != 0).then_some(tid);
        }
        None
    }

    fn is_object_array_type_id(&self, array_type_id: u32) -> bool {
        array_type_id != 0 && array_type_id == self.object_array_type_id
    }

    fn resolve_string_layout(&self) -> Option<ristretto_jit::fast::StringLayout> {
        let compiler = self.ctx.compiler?;
        compiler.string_layout.get().copied()
    }

    fn resolve_integer_layout(&self) -> Option<ristretto_jit::fast::IntegerLayout> {
        let compiler = self.ctx.compiler?;
        compiler.integer_layout.get().copied()
    }

    fn resolve_reference_referent_offset(&self) -> Option<u32> {
        let compiler = self.ctx.compiler?;
        compiler.reference_referent_offset.get().copied()
    }

    fn resolve_memory_session_layout(&self) -> Option<(u32, u32)> {
        let compiler = self.ctx.compiler?;
        compiler.memory_session_layout.get().copied()
    }

    fn is_cold_throw_hot(&self, method_ptr: usize) -> bool {
        self.ctx
            .compiler
            .is_some_and(|compiler| compiler.is_cold_throw_hot(method_ptr))
    }

    fn is_reference_refers_to0_owner(
        &self,
        caller_class_ptr: usize,
        target_class_name: &[u8],
    ) -> bool {
        self.by_ptr
            .get(&caller_class_ptr)
            .is_some_and(|owner| owner.class.name().as_bytes() == target_class_name)
    }

    fn resolve_interned_string(
        &self,
        text: &str,
    ) -> Option<(usize, Arc<dyn std::any::Any + Send + Sync>)> {
        let pool = self.ctx.string_pool?;
        let jstr = ristretto_classfile::JavaStr::try_from_str(text).ok()?;
        let obj = pool.lookup_live_object(jstr)?;
        let ptr = obj.header_ptr() as usize;
        (ptr != 0).then(|| (ptr, Arc::new(obj) as Arc<dyn std::any::Any + Send + Sync>))
    }

    fn has_constant_pool_patch(&self, caller_class_ptr: usize, cp_index: u16) -> bool {
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return true;
        };
        !matches!(caller_owner.class.constant_pool_patch(cp_index), Ok(None))
    }

    fn is_array_store_compatible(&self, array_type_id: u32, value_type_id: u32) -> bool {
        if array_type_id == 0 || value_type_id == 0 {
            return false;
        }
        if array_type_id == self.object_array_type_id {
            return true;
        }
        let Some(arr_cls) = cha::class_for_type_id(self.ctx.gc, array_type_id) else {
            return false;
        };
        let Some(val_cls) = cha::class_for_type_id(self.ctx.gc, value_type_id) else {
            return false;
        };
        if !arr_cls.is_array() {
            return false;
        }
        let arr_name = arr_cls.name();
        if arr_name == "[Ljava/lang/Object;" {
            return true;
        }
        if arr_name.starts_with("[L") {
            let comp_name = arr_cls.array_component_type();
            if val_cls.is_array() {
                return matches!(
                    comp_name,
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                );
            }
            let Some(comp_cls) = self.lookup_linked_class(&arr_cls, comp_name) else {
                return false;
            };
            return comp_cls.is_linked() && cha::is_class_assignable_to(&val_cls, &comp_cls);
        }
        if arr_name.starts_with("[[") && val_cls.is_array() {
            return arr_cls.array_component_type() == val_cls.name()
                && same_class_loader(&arr_cls, &val_cls);
        }
        false
    }

    #[expect(
        clippy::too_many_lines,
        reason = "resolves MH-thunk, primitive-array, final-class, and primary-display type-check metadata"
    )]
    fn resolve_type_check_target(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ristretto_jit::fast::ResolvedTypeCheck> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        if let Some(thunk) = &caller_owner.mh_thunk
            && let Some(target) = thunk.classes_by_cp.get(&cp_index)
        {
            if target.name() == "java/lang/Object" {
                return Some(ristretto_jit::fast::ResolvedTypeCheck {
                    target_type_id: 0,
                    is_exact_iff: false,
                    is_any_object: true,
                    primary_depth: None,
                    owner: None,
                });
            }
            if let Some(prim_tid) = primitive_array_type_id(target.name()) {
                return Some(ristretto_jit::fast::ResolvedTypeCheck {
                    target_type_id: prim_tid,
                    is_exact_iff: true,
                    is_any_object: false,
                    primary_depth: None,
                    owner: None,
                });
            }
            if !target.is_linked() || target.is_interface() || target.is_array() {
                return None;
            }
            let target_type_id = target.gc_type_id(self.ctx.gc).ok()?;
            let is_exact_iff = target
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::FINAL);
            let primary_depth = (!is_exact_iff)
                .then(|| target.primary_depth_fast())
                .flatten();
            return Some(ristretto_jit::fast::ResolvedTypeCheck {
                target_type_id,
                is_exact_iff,
                is_any_object: false,
                primary_depth,
                owner: Some(target.clone()),
            });
        }
        let caller_class = &caller_owner.class;
        let target_class_name = caller_owner
            .class_file
            .constant_pool
            .try_get_class(cp_index)
            .ok()?;
        let target_str = target_class_name.to_str_lossy();
        if target_str.as_ref() == "java/lang/Object" {
            return Some(ristretto_jit::fast::ResolvedTypeCheck {
                target_type_id: 0,
                is_exact_iff: false,
                is_any_object: true,
                primary_depth: None,
                owner: None,
            });
        }
        if let Some(prim_tid) = primitive_array_type_id(target_str.as_ref()) {
            return Some(ristretto_jit::fast::ResolvedTypeCheck {
                target_type_id: prim_tid,
                is_exact_iff: true,
                is_any_object: false,
                primary_depth: None,
                owner: None,
            });
        }
        let target = &self.by_name.get(target_str.as_ref())?.class;
        if !target.is_linked()
            || target.is_interface()
            || target.is_array()
            || !compatible_inline_loader(caller_class, target)
        {
            return None;
        }
        let same_pkg = caller_class.same_runtime_package(target).unwrap_or(false);
        let is_public = target
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC);
        if !is_public && !same_pkg {
            return None;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = target.module_name().ok().flatten();
        if caller_mod != target_mod {
            let std_java_base_exported = target_mod.as_deref() == Some("java.base")
                && is_public
                && (target.name().starts_with("java/lang/")
                    || target.name().starts_with("java/util/")
                    || target.name().starts_with("java/io/")
                    || target.name().starts_with("java/nio/"));
            if !std_java_base_exported {
                return None;
            }
        }
        let target_type_id = target.gc_type_id(self.ctx.gc).ok()?;
        let is_exact_iff = target
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::FINAL);
        let primary_depth = (!is_exact_iff)
            .then(|| target.primary_depth_fast())
            .flatten();
        Some(ristretto_jit::fast::ResolvedTypeCheck {
            target_type_id,
            is_exact_iff,
            is_any_object: false,
            primary_depth,
            owner: Some(target.clone()),
        })
    }
}

#[inline]
fn primitive_array_type_id(name: &str) -> Option<u32> {
    match name {
        "[Z" => Some(ristretto_gc::TYPE_ID_BOOLEAN_ARRAY),
        "[B" => Some(ristretto_gc::TYPE_ID_BYTE_ARRAY),
        "[C" => Some(ristretto_gc::TYPE_ID_CHAR_ARRAY),
        "[S" => Some(ristretto_gc::TYPE_ID_SHORT_ARRAY),
        "[I" => Some(ristretto_gc::TYPE_ID_INT_ARRAY),
        "[J" => Some(ristretto_gc::TYPE_ID_LONG_ARRAY),
        "[F" => Some(ristretto_gc::TYPE_ID_FLOAT_ARRAY),
        "[D" => Some(ristretto_gc::TYPE_ID_DOUBLE_ARRAY),
        _ => None,
    }
}

impl VmInlineProvider<'_> {
    /// Returns the root declaring class of the method being compiled.
    #[inline]
    pub(super) const fn root_class(&self) -> &Arc<Class> {
        &self.root_class
    }

    /// Returns all unloadable `Arc<Class>` pointers referenced by buffered unrooted IC
    /// registrations so `collect_inlined_class_ptrs` guarantees eviction if any of them unloads.
    pub(super) fn pending_unloadable_class_ptrs(&self) -> Vec<usize> {
        let pending = self
            .pending_unloadable_ic_refs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut ptrs = Vec::with_capacity(pending.len());
        for &(cls_ptr, _, _) in pending.iter() {
            if cls_ptr != 0 && !ptrs.contains(&cls_ptr) {
                ptrs.push(cls_ptr);
            }
        }
        ptrs
    }

    /// Commits buffered unrooted IC references to `compiler.unloadable_ic_refs` under the
    /// publication lock (`retired_fast_functions`), returning the temporarily pinned `GcObject`s
    /// so the caller can drop them after releasing the publication lock.
    pub(super) fn commit_pending_unloadable_ic_refs(
        &self,
        compiler: &Compiler,
    ) -> Vec<ristretto_classloader::GcObject> {
        let drained = std::mem::take(
            &mut *self
                .pending_unloadable_ic_refs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let mut pinned = Vec::with_capacity(drained.len());
        for (cls_ptr, chv, live_obj) in drained {
            pinned.push(compiler.register_unloadable_ic_chv_pinned(cls_ptr, chv, live_obj));
        }
        pinned
    }

    fn lookup_linked_class(&self, caller_class: &Arc<Class>, name: &str) -> Option<Arc<Class>> {
        let owner = self.by_name.get(name)?;
        compatible_inline_loader(caller_class, &owner.class).then(|| owner.class.clone())
    }

    fn is_class_accessible_from(caller_class: &Arc<Class>, target: &Arc<Class>) -> bool {
        if !target.is_linked() || !compatible_inline_loader(caller_class, target) {
            return false;
        }
        let same_pkg = caller_class.same_runtime_package(target).unwrap_or(false);
        let is_public = target
            .class_file()
            .access_flags
            .contains(ristretto_classfile::ClassAccessFlags::PUBLIC);
        if !is_public && !same_pkg {
            return false;
        }
        let caller_mod = caller_class.module_name().ok().flatten();
        let target_mod = target.module_name().ok().flatten();
        if caller_mod != target_mod {
            let std_java_base_exported = target_mod.as_deref() == Some("java.base")
                && is_public
                && (target.name().starts_with("java/lang/")
                    || target.name().starts_with("java/util/")
                    || target.name().starts_with("java/io/")
                    || target.name().starts_with("java/nio/"));
            if !std_java_base_exported {
                return false;
            }
        }
        true
    }

    fn build_resolved_alloc_info(
        &self,
        target: &Arc<Class>,
    ) -> Option<ristretto_jit::fast::ResolvedAllocInfo> {
        let layout = target.instance_layout().ok()?;
        if (layout.instance_size as usize) > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let type_id = target.gc_type_id(self.ctx.gc).ok()?;
        let is_initialized =
            matches!(target.is_initialized(), Ok(true)) || has_trivial_init_chain(target);
        let is_finalizable = layout.has_finalizer;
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

    fn owner_for_class(
        &self,
        class: &Arc<Class>,
    ) -> Option<&Arc<crate::fast_jit::CompiledClassOwner>> {
        if let Some(owner) = self
            .by_name
            .get(class.name())
            .filter(|o| Arc::ptr_eq(&o.class, class))
        {
            return Some(owner);
        }
        self.by_ptr
            .values()
            .find(|o| o.mh_thunk.is_none() && Arc::ptr_eq(&o.class, class))
    }

    /// Returns the `*const CompiledClassOwner` pointer identity corresponding to `declaring_class`
    /// so `FastCompiler`'s `emit.declaring_class_ptr == resolved.declaring_class_ptr` check
    /// compares matching pointer domains (`*const CompiledClassOwner` vs `*const CompiledClassOwner`).
    fn owner_ptr_for_class(&self, caller_class_ptr: usize, declaring_class: &Arc<Class>) -> usize {
        if let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr)
            && caller_owner.mh_thunk.is_none()
            && Arc::ptr_eq(&caller_owner.class, declaring_class)
        {
            return caller_class_ptr;
        }
        self.owner_for_class(declaring_class)
            .map_or(0, |owner| Arc::as_ptr(owner) as usize)
    }

    fn resolve_accessible_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<(Arc<Class>, Arc<ristretto_classloader::Field>)> {
        let caller_owner = self.by_ptr.get(&caller_class_ptr)?;
        if let Some(thunk) = &caller_owner.mh_thunk
            && let Some((declaring_class, field)) = thunk.fields_by_cp.get(&cp_index)
        {
            return declaring_class
                .is_linked()
                .then(|| (declaring_class.clone(), field.clone()));
        }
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
        let accessible = same_verified_nest(caller_class, &declaring_class)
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
