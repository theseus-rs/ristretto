use super::cache_key;
use super::policy::{
    can_redefine_classes, is_daemon_blocking_method, is_jdk_class_name, is_stack_sensitive_method,
};
use crate::{Thread, VM};
use ristretto_classloader::{Class, Method};
use std::sync::Arc;

pub(super) struct VmInlineProvider<'a> {
    pub(super) vm: &'a VM,
    allow_inlining: bool,
    /// Pointer to the root `CompiledClassOwner` when compiling `<clinit>`, allowing the class
    /// initializer to fold writes to its own `static final` primitive fields while `BeingInitialized`.
    root_is_clinit_ptr: Option<usize>,
    pub(super) by_ptr: ahash::AHashMap<usize, Arc<crate::fast_jit::CompiledClassOwner>>,
    by_name: ahash::AHashMap<String, Arc<crate::fast_jit::CompiledClassOwner>>,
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
        Ok(Some(loader)) => loader.loader_type().is_some(),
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

#[expect(
    clippy::too_many_lines,
    reason = "inline provider preloads bounded bytecode call graphs with security and loader guards"
)]
pub(super) async fn preload_inline_provider<'a>(
    vm: &'a VM,
    thread: &Thread,
    root_owner: &Arc<crate::fast_jit::CompiledClassOwner>,
    root_method: &Arc<Method>,
) -> VmInlineProvider<'a> {
    const PRELOAD_MAX_DEPTH: usize = 5;
    const PRELOAD_MAX_METHODS: usize = 64;

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    register_inline_owner(root_owner, &mut by_ptr, &mut by_name);

    // Avoid triggering extra class loads when compiling JDK library methods, when a
    // SecurityManager is active, or when the owning class was defined by a custom Java
    // ClassLoader (speculative compile-time loading runs before the callee frame is pushed and
    // would observe the caller's AccessControlContext or premature loadClass side effects).
    let root_is_builtin = is_builtin_loader(&root_owner.class);
    let allow_speculative_preload = !is_jdk_class_name(root_owner.class.name())
        && thread.active_security_manager().await.is_none()
        && root_is_builtin;
    let root_loader = root_owner.class.class_loader().ok().flatten();
    if root_is_builtin {
        let mut visited_methods = ahash::AHashSet::default();
        visited_methods.insert(cache_key(root_method));
        let mut worklist = vec![(root_owner.clone(), root_method.clone(), 0usize)];

        while let Some((cur_owner, cur_method, depth)) = worklist.pop() {
            if depth > PRELOAD_MAX_DEPTH || visited_methods.len() >= PRELOAD_MAX_METHODS {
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
            for ins in instructions {
                let (class_index, method_nat) = match ins {
                    ristretto_classfile::attributes::Instruction::Invokestatic(i)
                    | ristretto_classfile::attributes::Instruction::Invokespecial(i)
                    | ristretto_classfile::attributes::Instruction::Invokevirtual(i) => {
                        if let Some(ristretto_classfile::Constant::MethodRef {
                            class_index,
                            name_and_type_index,
                        }) = cp.get(*i)
                        {
                            (*class_index, Some(*name_and_type_index))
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
                            (*class_index, None)
                        } else {
                            continue;
                        }
                    }
                    ristretto_classfile::attributes::Instruction::New(i) => (*i, None),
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
                if depth < PRELOAD_MAX_DEPTH
                    && visited_methods.len() < PRELOAD_MAX_METHODS
                    && let Some(name_and_type_index) = method_nat
                    && let Ok((name_idx, desc_idx)) = cp.try_get_name_and_type(name_and_type_index)
                    && let (Ok(mname), Ok(mdesc)) =
                        (cp.try_get_utf8(*name_idx), cp.try_get_utf8(*desc_idx))
                    && let Ok(resolved) =
                        target_class.resolve_method(&mname.to_str_lossy(), &mdesc.to_str_lossy())
                    && compatible_inline_loader(&cur_owner.class, &resolved.declaring_class)
                    && visited_methods.insert(cache_key(&resolved.method))
                {
                    register_inline_class(&resolved.declaring_class, &mut by_ptr, &mut by_name);
                    if let Some(decl_owner) = by_name.get(resolved.declaring_class.name()).cloned()
                    {
                        worklist.push((decl_owner, resolved.method, depth + 1));
                    }
                }
            }
        }
    }

    VmInlineProvider {
        vm,
        allow_inlining: !can_redefine_classes(vm),
        root_is_clinit_ptr: (root_method.name() == "<clinit>")
            .then_some(Arc::as_ptr(root_owner) as usize),
        by_ptr,
        by_name,
    }
}

impl ristretto_jit::fast::InlineProvider for VmInlineProvider<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "JVMS method resolution, access validation, and dispatch gating kept inline together"
    )]
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
        f: &mut ristretto_jit::fast::InlineCalleeCallback<'_>,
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
        let target_name_str = target_class_name.to_str_lossy();
        let Some(referenced_owner) = self.by_name.get(target_name_str.as_ref()) else {
            return false;
        };
        let referenced_class = &referenced_owner.class;
        if referenced_class.is_interface()
            || referenced_class.is_array()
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
        let Ok(resolved) = referenced_class.resolve_method(&method_name_str, &descriptor_str)
        else {
            return false;
        };

        let target = match invoke_kind {
            ristretto_jit::fast::FAST_INVOKE_STATIC => {
                if !resolved.method.is_static() {
                    return false;
                }
                if !Arc::ptr_eq(&resolved.declaring_class, caller_class)
                    && !matches!(resolved.declaring_class.is_initialized(), Ok(true))
                {
                    return false;
                }
                resolved
            }
            ristretto_jit::fast::FAST_INVOKE_SPECIAL => {
                if resolved.method.is_static() {
                    return false;
                }
                let Ok(selected) = referenced_class.select_special_method(caller_class, &resolved)
                else {
                    return false;
                };
                selected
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
                if !(class_is_final || method_is_final || resolved.method.is_private()) {
                    return false;
                }
                resolved
            }
            _ => return false,
        };

        let declaring = &target.declaring_class;
        let same_loader = same_class_loader(caller_class, declaring);
        if !compatible_inline_loader(caller_class, declaring) {
            return false;
        }
        let method = &target.method;
        if !same_loader
            && (!method.is_public()
                || !method_descriptor_is_bootstrap_only(method)
                || declaring.module_name().ok().flatten().as_deref() != Some("java.base"))
        {
            return false;
        }
        if method.is_native()
            || method.is_abstract()
            || (!declaring.is_verified() && Thread::should_verify_class(self.vm, declaring))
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
        let decl_same_pkg = caller_class
            .same_runtime_package(declaring)
            .unwrap_or(false);
        let accessible = if method.is_private() {
            Arc::ptr_eq(caller_class, declaring)
        } else if method.is_public() {
            true
        } else {
            decl_same_pkg
        };
        if !accessible {
            return false;
        }
        if self
            .vm
            .method_registry()
            .method(declaring.name(), method.name(), method.descriptor())
            .is_some()
        {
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
            owner,
        );
        true
    }

    fn is_object_init_noop(&self, caller_class_ptr: usize) -> bool {
        let Some(caller_owner) = self.by_ptr.get(&caller_class_ptr) else {
            return false;
        };
        self.vm
            .compiler()
            .is_some_and(|compiler| compiler.can_elide_object_init(self.vm, &caller_owner.class))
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
        let (byte_offset, _) = declaring_class.field_byte_offset(slot).ok()?;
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
        let declaring_ptr = self.owner_ptr_for_class(caller_class_ptr, &declaring_class);
        let owner: Arc<dyn std::any::Any + Send + Sync> = Arc::new((storage, declaring_class));
        Some(ristretto_jit::fast::ResolvedStaticField {
            cell_ptr,
            is_volatile: flags.contains(ristretto_classfile::FieldAccessFlags::VOLATILE),
            is_final: flags.contains(ristretto_classfile::FieldAccessFlags::FINAL),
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
                && caller_class
                    .same_runtime_package(&declaring_class)
                    .unwrap_or(false));
        if !accessible {
            return None;
        }
        Some((declaring_class, field))
    }
}
