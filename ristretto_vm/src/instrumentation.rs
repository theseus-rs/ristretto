//! Java instrumentation (`java.lang.instrument`) runtime support: agent startup,
//! load-time `ClassFileTransformer` execution, atomic class redefinition & retransformation,
//! and native method prefix resolution.

use super::Thread;
use crate::Error::InternalError;
use crate::JavaError::{
    ClassFormatError, NoClassDefFoundError, UnmodifiableClassException,
    UnsupportedOperationException,
};
use crate::configuration::VerifyMode;
use crate::java_object::JavaObject;
use crate::{Result, VM};
use ristretto_classfile::{ClassFile, JAVA_8, JAVA_9, JAVA_21, JavaStr};
use ristretto_classloader::manifest::{
    AGENT_CLASS, BOOT_CLASS_PATH, CAN_REDEFINE_CLASSES, CAN_RETRANSFORM_CLASSES,
    CAN_SET_NATIVE_METHOD_PREFIX, CLASS_PATH, LAUNCHER_AGENT_CLASS, PREMAIN_CLASS,
};
use ristretto_classloader::{
    Class, ClassLoader, ClassLoaderType, ClassPathEntry, Reference, Value,
};
use ristretto_gc::ObjectId;
use ristretto_types::{AgentCapabilities, ClassTransformRequest, InstrumentationManager};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct TransformGuard<'a> {
    set: &'a Mutex<HashSet<(Option<ObjectId>, String)>>,
    key: (Option<ObjectId>, String),
}

impl Drop for TransformGuard<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

fn is_primitive_name(name: &str) -> bool {
    matches!(
        name,
        "boolean" | "byte" | "char" | "double" | "float" | "int" | "long" | "short" | "void"
    )
}

fn is_instrumentation_internal(internal_name: &str) -> bool {
    internal_name.starts_with("sun/instrument/")
        || internal_name.starts_with("java/lang/instrument/")
}

fn parse_manifest_bool(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
}

fn resolve_relative_entry(jar_path: &Path, entry: &str) -> PathBuf {
    let entry_path = Path::new(entry);
    if entry_path.is_absolute() {
        entry_path.to_path_buf()
    } else if let Some(parent) = jar_path.parent()
        && !parent.as_os_str().is_empty()
    {
        parent.join(entry_path)
    } else {
        entry_path.to_path_buf()
    }
}

/// Walk up from `loader` to find the built-in `System` class loader (or `loader` if none).
pub(crate) async fn find_system_loader(loader: &Arc<ClassLoader>) -> Arc<ClassLoader> {
    let mut current = Some(loader.clone());
    while let Some(cur) = current {
        if cur.loader_type() == Some(ClassLoaderType::System) {
            return cur;
        }
        current = cur.parent().await;
    }
    loader.clone()
}

/// Append a JAR path to the Java `AppClassLoader` search path via
/// `appendToClassPathForInstrumentation(Ljava/lang/String;)V` (present on JDK 8–25).
pub(crate) async fn append_to_java_app_class_loader(thread: &Thread, jar_path: &str) -> Result<()> {
    let sys_cl = thread
        .invoke(
            "java/lang/ClassLoader",
            "getSystemClassLoader()Ljava/lang/ClassLoader;",
            &[] as &[Value],
        )
        .await?
        .unwrap_or_else(Value::null);
    if sys_cl.is_null() {
        return Ok(());
    }
    let sys_class = {
        let obj = sys_cl.as_object_ref()?;
        obj.class().clone()
    };
    let Some(method) = sys_class.method(
        "appendToClassPathForInstrumentation",
        "(Ljava/lang/String;)V",
    ) else {
        return Ok(());
    };
    let jar_value = jar_path.to_object(thread).await?;
    let _ = thread
        .execute(&sys_class, &method, &[sys_cl, jar_value])
        .await?;
    Ok(())
}

impl Thread {
    /// Load a class through `loader`, running active `ClassFileTransformer` chains on raw
    /// classfile bytes without polluting process-global `IMAGE_CACHE` or `Jar` caches.
    pub(crate) async fn load_class_with_instrumentation(
        &self,
        loader: &Arc<ClassLoader>,
        class_name: &JavaStr,
    ) -> Result<Arc<Class>> {
        let vm = self.vm()?;
        let has_transformers = InstrumentationManager::try_for_vm(&*vm)
            .is_some_and(|mgr| mgr.has_active_transformers());
        if !has_transformers {
            return Ok(loader.load(class_name).await?);
        }

        let internal_name = class_name.to_str_lossy().replace('.', "/");
        if internal_name.starts_with('[')
            || is_primitive_name(&internal_name)
            || is_instrumentation_internal(&internal_name)
        {
            return Ok(loader.load(class_name).await?);
        }

        // Build parent-delegation chain from bootstrap (index 0) down to `loader`.
        let mut chain = Vec::new();
        let mut cur = Some(loader.clone());
        while let Some(l) = cur {
            cur = l.parent().await;
            chain.push(l);
        }
        chain.reverse();

        // Fast path: already loaded anywhere in the delegation chain.
        let internal_jstr = JavaStr::cow_from_str(&internal_name);
        for candidate in &chain {
            if let Some(existing) = candidate.find_loaded(&internal_jstr).await {
                return Ok(existing);
            }
        }

        // Parent-first raw byte lookup, transforming outside all classloader locks.
        for defining_loader in &chain {
            let Ok((raw_bytes, code_source_url)) =
                defining_loader.read_class_bytes(&internal_name).await
            else {
                continue;
            };

            let loader_obj = self.java_loader_for(&vm, defining_loader).await;
            let module_obj =
                Self::module_for_loading_class(&vm, defining_loader, &loader_obj, &internal_name);

            let (transformed_bytes, retransform_base) = self
                .transform_class_file_bytes(ClassTransformRequest {
                    class_loader: &loader_obj,
                    module: &module_obj,
                    class_name: &internal_name,
                    class_being_redefined: &Value::Object(None),
                    protection_domain: &Value::Object(None),
                    classfile_buffer: raw_bytes,
                    is_retransform: false,
                })
                .await?;

            // Re-check cache in case a transformer re-entrantly loaded the class.
            if let Some(existing) = defining_loader.find_loaded(&internal_jstr).await {
                return Ok(existing);
            }

            let mut class_file = ClassFile::from_bytes(&transformed_bytes)
                .map_err(|error| ClassFormatError(error.to_string()))?;
            class_file.code_source_url = code_source_url;
            let (class, _) = defining_loader
                .define_class_from_file(class_file, Some(Arc::from(retransform_base)))
                .await?;
            return Ok(class);
        }

        Ok(loader.load(class_name).await?)
    }

    async fn java_loader_for(&self, vm: &Arc<VM>, loader: &Arc<ClassLoader>) -> Value {
        if loader.loader_type() == Some(ClassLoaderType::Bootstrap) {
            return Value::Object(None);
        }
        if let Some(obj) = loader.object().await {
            return obj;
        }
        if loader.loader_type() == Some(ClassLoaderType::System) {
            let (holder, field) = if *vm.java_class_file_version() <= JAVA_8 {
                ("java/lang/ClassLoader", "scl")
            } else {
                ("jdk/internal/loader/ClassLoaders", "APP_LOADER")
            };
            let root = vm.root_class_loader();
            if let Ok(bootstrap) = root.bootstrap().await
                && let Some(holder_class) =
                    bootstrap.find_loaded(&JavaStr::cow_from_str(holder)).await
                && let Ok(val) = holder_class.static_value(field)
                && !val.is_null()
            {
                return val;
            }
        }
        Value::Object(None)
    }

    fn module_for_loading_class(
        vm: &Arc<VM>,
        defining_loader: &Arc<ClassLoader>,
        loader_obj: &Value,
        internal_name: &str,
    ) -> Value {
        if *vm.java_class_file_version() < JAVA_9 {
            return Value::Object(None);
        }
        let package = ClassLoader::package_from_class_name(internal_name);
        if defining_loader.loader_type() == Some(ClassLoaderType::Bootstrap) || loader_obj.is_null()
        {
            return vm
                .module_system()
                .get_module_for_package(package)
                .or_else(|| vm.module_system().boot_unnamed_module())
                .unwrap_or_else(Value::null);
        }
        if let Ok(obj) = loader_obj.as_object_ref()
            && let Ok(unnamed) = obj.value("unnamedModule")
            && !unnamed.is_null()
        {
            return unnamed;
        }
        Value::Object(None)
    }

    /// Run registered instrumentation `ClassFileTransformer` chains on `request.classfile_buffer`.
    ///
    /// Returns `(final_bytes, retransform_base_bytes)`.
    #[expect(
        clippy::too_many_lines,
        reason = "implements JVMTI two-phase non-retransformable + retransformable ClassFileTransformer pipeline with re-entrancy guard"
    )]
    pub(crate) async fn transform_class_file_bytes(
        &self,
        request: ClassTransformRequest<'_>,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let vm = self.vm()?;
        let Some(mgr) = InstrumentationManager::try_for_vm(&*vm) else {
            let buf = request.classfile_buffer;
            return Ok((buf.clone(), buf));
        };
        if !mgr.has_active_transformers() || is_instrumentation_internal(request.class_name) {
            let buf = request.classfile_buffer;
            return Ok((buf.clone(), buf));
        }

        let loader_id = match request.class_loader {
            Value::Object(Some(obj)) => Some(obj.identity()),
            _ => None,
        };
        let guard_key = (loader_id, request.class_name.to_owned());
        {
            let mut active = self
                .transforming_classes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !active.insert(guard_key.clone()) {
                let buf = request.classfile_buffer;
                return Ok((buf.clone(), buf));
            }
        }
        let _guard = TransformGuard {
            set: &self.transforming_classes,
            key: guard_key,
        };

        let agents = mgr.agents();
        let mut current = request.classfile_buffer;

        if request.is_retransform {
            for agent in &agents {
                if !agent.has_retransformable_transformers() {
                    continue;
                }
                let Some(instance) = agent.instance() else {
                    continue;
                };
                if let Some(updated) = self
                    .invoke_instrumentation_transform(
                        &vm,
                        &instance,
                        request.module,
                        request.class_loader,
                        request.class_name,
                        request.class_being_redefined,
                        request.protection_domain,
                        &current,
                        true,
                    )
                    .await?
                {
                    current = updated;
                }
            }
            return Ok((current.clone(), current));
        }

        // Initial load: Phase 1 — non-retransformable transformers across all agents.
        for agent in &agents {
            if !agent.has_transformers() {
                continue;
            }
            let Some(instance) = agent.instance() else {
                continue;
            };
            if let Some(updated) = self
                .invoke_instrumentation_transform(
                    &vm,
                    &instance,
                    request.module,
                    request.class_loader,
                    request.class_name,
                    request.class_being_redefined,
                    request.protection_domain,
                    &current,
                    false,
                )
                .await?
            {
                current = updated;
            }
        }

        let retransform_base = current.clone();

        // Initial load: Phase 2 — retransformable transformers across all agents.
        for agent in &agents {
            if !agent.has_retransformable_transformers() {
                continue;
            }
            let Some(instance) = agent.instance() else {
                continue;
            };
            if let Some(updated) = self
                .invoke_instrumentation_transform(
                    &vm,
                    &instance,
                    request.module,
                    request.class_loader,
                    request.class_name,
                    request.class_being_redefined,
                    request.protection_domain,
                    &current,
                    true,
                )
                .await?
            {
                current = updated;
            }
        }

        Ok((current, retransform_base))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors sun.instrument.InstrumentationImpl.transform signature"
    )]
    async fn invoke_instrumentation_transform(
        &self,
        vm: &Arc<VM>,
        instance: &Value,
        module: &Value,
        class_loader: &Value,
        class_name: &str,
        class_being_redefined: &Value,
        protection_domain: &Value,
        bytes: &[u8],
        is_retransformer: bool,
    ) -> Result<Option<Vec<u8>>> {
        let gc = vm.garbage_collector();
        let signed_bytes: Vec<i8> = bytes.iter().map(|&b| i8::from_ne_bytes([b])).collect();
        let byte_array = Value::try_new_object_async(gc, Reference::from(signed_bytes)).await?;
        let name_str = class_name.to_object(self).await?;

        let impl_class = {
            let obj = instance.as_object_ref()?;
            obj.class().clone()
        };

        let result = if *vm.java_class_file_version() <= JAVA_8 {
            let method = impl_class.try_get_method(
                "transform",
                "(Ljava/lang/ClassLoader;Ljava/lang/String;Ljava/lang/Class;Ljava/security/ProtectionDomain;[BZ)[B",
            )?;
            self.execute(
                &impl_class,
                &method,
                &[
                    instance.clone(),
                    class_loader.clone(),
                    name_str,
                    class_being_redefined.clone(),
                    protection_domain.clone(),
                    byte_array,
                    Value::from(is_retransformer),
                ],
            )
            .await?
        } else {
            let method = impl_class.try_get_method(
                "transform",
                "(Ljava/lang/Module;Ljava/lang/ClassLoader;Ljava/lang/String;Ljava/lang/Class;Ljava/security/ProtectionDomain;[BZ)[B",
            )?;
            self.execute(
                &impl_class,
                &method,
                &[
                    instance.clone(),
                    module.clone(),
                    class_loader.clone(),
                    name_str,
                    class_being_redefined.clone(),
                    protection_domain.clone(),
                    byte_array,
                    Value::from(is_retransformer),
                ],
            )
            .await?
        };

        let Some(ref_val @ Value::Object(Some(_))) = result else {
            return Ok(None);
        };
        let guard = ref_val.as_byte_vec_ref()?;
        let out: Vec<u8> = guard.iter().map(|&b| b.to_ne_bytes()[0]).collect();
        Ok(Some(out))
    }

    async fn verify_redefined_class_file(
        &self,
        vm: &Arc<VM>,
        class: &Arc<Class>,
        new_class_file: &ClassFile<'static>,
    ) -> Result<()> {
        if vm.configuration().verify_mode() == VerifyMode::None {
            return Ok(());
        }
        if let Err(failure) = self
            .verify_class_file_with_demand_loading(class, new_class_file)
            .await
        {
            return Err(Self::verification_failure_to_error(class.name(), &failure));
        }
        Ok(())
    }

    async fn mirror_context_for_retransform(
        &self,
        class: &Arc<Class>,
    ) -> Result<(Value, Value, Value, Value)> {
        let mirror = class.to_object(self).await?;
        let (class_loader, module, protection_domain) = {
            let obj = mirror.as_object_ref()?;
            let cl = obj.value("classLoader").unwrap_or_else(|_| Value::null());
            let module = obj.value("module").unwrap_or_else(|_| Value::null());
            (cl, module, Value::Object(None))
        };
        Ok((mirror, class_loader, module, protection_domain))
    }

    fn increment_class_redefined_count(class: &Class) {
        if let Ok(Some(mirror @ Value::Object(Some(_)))) = class.object()
            && let Ok(mut obj) = mirror.as_object_mut()
            && let Ok(Value::Int(count)) = obj.value("classRedefinedCount")
        {
            let _ = obj.set_value("classRedefinedCount", Value::Int(count.wrapping_add(1)));
        }
    }

    /// Atomically redefine one or more loaded classes via `Instrumentation.redefineClasses0`.
    pub(crate) async fn redefine_classes(
        &self,
        agent_handle: i64,
        definitions: Vec<(Arc<Class>, Vec<u8>)>,
    ) -> Result<()> {
        let vm = self.vm()?;
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let Some(agent) = mgr.agent(agent_handle) else {
            return Err(InternalError(
                "Invalid instrumentation agent handle".to_string(),
            ));
        };
        if !agent.capabilities().can_redefine_classes {
            return Err(UnsupportedOperationException(
                "redefineClasses is not supported in this environment".to_string(),
            )
            .into());
        }
        if definitions.is_empty() {
            return Ok(());
        }

        // Phase A: Validate and transform every class before mutating any.
        let mut prepared: Vec<(Arc<Class>, ClassFile<'static>, Vec<u8>)> =
            Vec::with_capacity(definitions.len());

        for (class, supplied_bytes) in definitions {
            if class.is_primitive() || class.is_array() || class.is_hidden() {
                return Err(UnmodifiableClassException(class.name().to_owned()).into());
            }
            // Validate supplied bytes parse cleanly before passing to transformers.
            let initial_cf = ClassFile::from_bytes(&supplied_bytes)
                .map_err(|error| ClassFormatError(error.to_string()))?;
            let supplied_name = initial_cf
                .class_name()
                .map_err(|error| ClassFormatError(error.to_string()))?;
            if supplied_name != class.name() {
                return Err(NoClassDefFoundError(format!(
                    "class names do not match: expected {}, got {supplied_name}",
                    class.name()
                ))
                .into());
            }

            let (mirror, class_loader, module, protection_domain) =
                self.mirror_context_for_retransform(&class).await?;

            let (final_bytes, _) = self
                .transform_class_file_bytes(ClassTransformRequest {
                    class_loader: &class_loader,
                    module: &module,
                    class_name: class.name(),
                    class_being_redefined: &mirror,
                    protection_domain: &protection_domain,
                    classfile_buffer: supplied_bytes.clone(),
                    is_retransform: true,
                })
                .await?;

            let mut new_cf = ClassFile::from_bytes(&final_bytes)
                .map_err(|error| ClassFormatError(error.to_string()))?;
            new_cf
                .code_source_url
                .clone_from(&class.class_file().code_source_url);

            if let Err(msg) = class.validate_redefinition(&new_cf) {
                if msg.starts_with("class names do not match") {
                    return Err(NoClassDefFoundError(msg).into());
                }
                return Err(UnsupportedOperationException(msg).into());
            }
            self.verify_redefined_class_file(&vm, &class, &new_cf)
                .await?;
            prepared.push((class, new_cf, supplied_bytes));
        }

        // Phase B: Atomic swap & VM/JIT invalidation.
        for (class, new_cf, new_base_bytes) in prepared {
            class.apply_redefinition(new_cf, Some(Arc::from(new_base_bytes)))?;
            Self::increment_class_redefined_count(&class);
        }
        vm.invalidate_method_caches();
        Ok(())
    }

    /// Atomically retransform one or more loaded classes via `Instrumentation.retransformClasses0`.
    pub(crate) async fn retransform_classes(
        &self,
        agent_handle: i64,
        classes: Vec<Arc<Class>>,
    ) -> Result<()> {
        let vm = self.vm()?;
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let Some(agent) = mgr.agent(agent_handle) else {
            return Err(InternalError(
                "Invalid instrumentation agent handle".to_string(),
            ));
        };
        if !agent.capabilities().can_retransform_classes {
            return Err(UnsupportedOperationException(
                "retransformClasses is not supported in this environment".to_string(),
            )
            .into());
        }
        if classes.is_empty() {
            return Ok(());
        }

        // Phase A: Validate and transform every class before mutating any.
        let mut prepared: Vec<(Arc<Class>, ClassFile<'static>)> = Vec::with_capacity(classes.len());

        for class in classes {
            if class.is_primitive() || class.is_array() || class.is_hidden() {
                return Err(UnmodifiableClassException(class.name().to_owned()).into());
            }

            let base_bytes = if let Some(saved) = class.retransform_base_bytes() {
                saved.to_vec()
            } else if let Ok(Some(loader)) = class.class_loader()
                && let Ok((raw, _)) = loader.read_class_bytes(class.name()).await
            {
                raw
            } else {
                let mut buf = Vec::new();
                class.class_file().to_bytes(&mut buf)?;
                buf
            };

            let (mirror, class_loader, module, protection_domain) =
                self.mirror_context_for_retransform(&class).await?;

            let (final_bytes, _) = self
                .transform_class_file_bytes(ClassTransformRequest {
                    class_loader: &class_loader,
                    module: &module,
                    class_name: class.name(),
                    class_being_redefined: &mirror,
                    protection_domain: &protection_domain,
                    classfile_buffer: base_bytes,
                    is_retransform: true,
                })
                .await?;

            let mut new_cf = ClassFile::from_bytes(&final_bytes)
                .map_err(|error| ClassFormatError(error.to_string()))?;
            new_cf
                .code_source_url
                .clone_from(&class.class_file().code_source_url);

            if let Err(msg) = class.validate_redefinition(&new_cf) {
                if msg.starts_with("class names do not match") {
                    return Err(NoClassDefFoundError(msg).into());
                }
                return Err(UnsupportedOperationException(msg).into());
            }
            self.verify_redefined_class_file(&vm, &class, &new_cf)
                .await?;
            prepared.push((class, new_cf));
        }

        // Phase B: Atomic swap & VM/JIT invalidation.
        for (class, new_cf) in prepared {
            class.apply_redefinition(new_cf, None)?;
            Self::increment_class_redefined_count(&class);
        }
        vm.invalidate_method_caches();
        Ok(())
    }

    /// Open an agent JAR, register its capabilities, update classloader search paths,
    /// instantiate `sun.instrument.InstrumentationImpl`, and invoke `premain` or `agentmain`.
    #[expect(
        clippy::too_many_lines,
        reason = "opens agent JAR manifest, syncs boot/system classpaths, instantiates version-specific InstrumentationImpl, and invokes premain/agentmain"
    )]
    pub(crate) async fn load_agent(
        &self,
        jar_path: &str,
        options: Option<&str>,
        is_dynamic: bool,
    ) -> Result<()> {
        let vm = self.vm()?;
        let (effective_jar, effective_options) = if is_dynamic
            && options.is_none()
            && !Path::new(jar_path).exists()
            && let Some((path_part, opt_part)) = jar_path.split_once('=')
        {
            (path_part, Some(opt_part))
        } else {
            (jar_path, options)
        };

        let entry = ClassPathEntry::new(effective_jar);
        let ClassPathEntry::Jar(jar) = &entry else {
            return Err(InternalError(format!(
                "Agent path is not a JAR file: {effective_jar}"
            )));
        };
        let manifest = jar.manifest().await?;

        let agent_class_name = if is_dynamic {
            manifest
                .attribute(LAUNCHER_AGENT_CLASS)
                .or_else(|| manifest.attribute(AGENT_CLASS))
        } else {
            manifest.attribute(PREMAIN_CLASS)
        };
        let Some(agent_class_name) = agent_class_name.map(str::trim).filter(|s| !s.is_empty())
        else {
            let attr = if is_dynamic {
                "Agent-Class / Launcher-Agent-Class"
            } else {
                "Premain-Class"
            };
            return Err(InternalError(format!(
                "Agent JAR {effective_jar} manifest missing {attr} attribute"
            )));
        };

        let capabilities = AgentCapabilities {
            can_redefine_classes: parse_manifest_bool(manifest.attribute(CAN_REDEFINE_CLASSES)),
            can_retransform_classes: parse_manifest_bool(
                manifest.attribute(CAN_RETRANSFORM_CLASSES),
            ),
            can_set_native_method_prefix: parse_manifest_bool(
                manifest.attribute(CAN_SET_NATIVE_METHOD_PREFIX),
            ),
        };

        if is_dynamic {
            let jar_path_buf = PathBuf::from(effective_jar);
            let root_loader = vm.root_class_loader();
            let system_loader = find_system_loader(root_loader).await;
            let bootstrap_loader = root_loader.bootstrap().await?;

            // Append Boot-Class-Path entries to bootstrap loader.
            if let Some(boot_cp) = manifest.attribute(BOOT_CLASS_PATH) {
                for rel in boot_cp.split_whitespace() {
                    let resolved = resolve_relative_entry(&jar_path_buf, rel);
                    bootstrap_loader.append_class_path_entry(ClassPathEntry::new(&resolved));
                }
            }

            // Append agent JAR (and any manifest Class-Path entries) to system loader + Java AppClassLoader.
            system_loader.append_class_path_entry(entry);
            append_to_java_app_class_loader(self, effective_jar).await?;
            if let Some(cp_attr) = manifest.attribute(CLASS_PATH) {
                for rel in cp_attr.split_whitespace() {
                    let resolved = resolve_relative_entry(&jar_path_buf, rel);
                    let resolved_str = resolved.to_string_lossy();
                    system_loader.append_class_path_entry(ClassPathEntry::new(&resolved));
                    append_to_java_app_class_loader(self, &resolved_str).await?;
                }
            }
        }

        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let always_transform_non_retransformable = *vm.java_class_file_version() <= JAVA_8;
        let agent_entry = mgr.register_agent(
            effective_jar.to_string(),
            capabilities,
            always_transform_non_retransformable,
        );
        if capabilities.can_redefine_classes || capabilities.can_retransform_classes {
            vm.invalidate_method_caches();
        }

        let impl_class = self.class("sun/instrument/InstrumentationImpl").await?;
        let gc = vm.garbage_collector();
        let instance_obj =
            ristretto_classloader::Object::new_in_async(gc, impl_class.clone()).await?;
        let instance = Value::try_from_object_async(gc, instance_obj).await?;

        if *vm.java_class_file_version() >= JAVA_21 {
            let ctor = impl_class.try_get_method("<init>", "(JZZZ)V")?;
            let _ = self
                .execute(
                    &impl_class,
                    &ctor,
                    &[
                        instance.clone(),
                        Value::Long(agent_entry.handle()),
                        Value::from(capabilities.can_redefine_classes),
                        Value::from(capabilities.can_set_native_method_prefix),
                        Value::from(false),
                    ],
                )
                .await?;
        } else {
            let ctor = impl_class.try_get_method("<init>", "(JZZ)V")?;
            let _ = self
                .execute(
                    &impl_class,
                    &ctor,
                    &[
                        instance.clone(),
                        Value::Long(agent_entry.handle()),
                        Value::from(capabilities.can_redefine_classes),
                        Value::from(capabilities.can_set_native_method_prefix),
                    ],
                )
                .await?;
        }

        agent_entry.set_instance(Some(instance.clone()));

        let class_name_val = agent_class_name.to_object(self).await?;
        let options_val = match effective_options {
            Some(opts) => opts.to_object(self).await?,
            None => Value::Object(None),
        };
        let entry_method_name = if is_dynamic {
            "loadClassAndCallAgentmain"
        } else {
            "loadClassAndCallPremain"
        };
        let entry_method = impl_class
            .try_get_method(entry_method_name, "(Ljava/lang/String;Ljava/lang/String;)V")?;
        let _ = self
            .execute(
                &impl_class,
                &entry_method,
                &[instance, class_name_val, options_val],
            )
            .await?;

        Ok(())
    }

    /// Attempt to resolve a `native` method by stripping registered instrumentation prefixes.
    pub(crate) fn resolve_prefixed_intrinsic(
        vm: &VM,
        class_name: &str,
        method_name: &str,
        method_descriptor: &str,
    ) -> Option<crate::intrinsic_methods::BoundIntrinsic> {
        let mgr = InstrumentationManager::try_for_vm(vm)?;
        if !mgr.has_native_prefixes() {
            return None;
        }
        let prefixes = mgr.all_native_method_prefixes();
        let registry = vm.method_registry();
        let mut current = method_name;
        loop {
            let mut stripped = false;
            for prefix in &prefixes {
                if let Some(rest) = current.strip_prefix(prefix.as_str()) {
                    if let Some(found) =
                        registry.bind_native_by_name(class_name, rest, method_descriptor)
                    {
                        return Some(found);
                    }
                    current = rest;
                    stripped = true;
                    break;
                }
            }
            if !stripped {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConfigurationBuilder;
    use crate::intrinsic_methods::BoundIntrinsic;

    #[tokio::test]
    async fn test_resolve_prefixed_intrinsic_builtin_and_custom() -> Result<()> {
        let config = ConfigurationBuilder::new()
            .add_sync_intrinsic("dev/example/Prefixed.op()V", |_, _| Ok(None))
            .build()?;
        let vm = VM::new(config).await?;

        assert!(
            Thread::resolve_prefixed_intrinsic(&vm, "dev/example/Prefixed", "__wrap_op", "()V")
                .is_none()
        );

        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let agent = mgr.register_agent(
            "agent.jar".to_string(),
            AgentCapabilities {
                can_set_native_method_prefix: true,
                ..AgentCapabilities::default()
            },
            false,
        );
        mgr.set_native_method_prefixes(
            agent.handle(),
            false,
            vec!["__outer_".to_string(), "__inner_".to_string()],
        );

        assert!(matches!(
            Thread::resolve_prefixed_intrinsic(&vm, "dev/example/Prefixed", "__outer_op", "()V"),
            Some(BoundIntrinsic::CustomSync(_))
        ));
        assert!(matches!(
            Thread::resolve_prefixed_intrinsic(
                &vm,
                "dev/example/Prefixed",
                "__outer___inner_op",
                "()V"
            ),
            Some(BoundIntrinsic::CustomSync(_))
        ));
        assert!(matches!(
            Thread::resolve_prefixed_intrinsic(&vm, "java/lang/Object", "__outer_hashCode", "()I"),
            Some(BoundIntrinsic::Builtin(_))
        ));
        assert!(
            Thread::resolve_prefixed_intrinsic(
                &vm,
                "dev/example/Prefixed",
                "__outer_missing",
                "()V"
            )
            .is_none()
        );
        Ok(())
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "test JAR entries are small (<64 KiB)"
    )]
    fn build_store_jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32_ieee(data);
            let len = data.len() as u32;
            let name_bytes = name.as_bytes();
            let name_len = name_bytes.len() as u16;
            // Local file header.
            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // STORE
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);
            // Central directory header.
            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&name_len.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);
        // End of central directory record.
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn build_simple_target_class(name: &str, ret_const: i32, extra_field: bool) -> Result<Vec<u8>> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{
            BaseType, ClassAccessFlags, ConstantPool, Field, FieldAccessFlags, FieldType, Method,
            MethodAccessFlags,
        };
        let mut cp = ConstantPool::new();
        let this_cls = cp.add_class(name)?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let code_name = cp.add_utf8("Code")?;
        let push_instr = if ret_const == 1 {
            Instruction::Iconst_1
        } else {
            Instruction::Iconst_2
        };
        let methods = vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cp.add_utf8("val")?,
            descriptor_index: cp.add_utf8("()I")?,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 1,
                max_locals: 0,
                code: vec![push_instr, Instruction::Ireturn],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        }];
        let mut fields = Vec::new();
        if extra_field {
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: cp.add_utf8("added")?,
                descriptor_index: cp.add_utf8("I")?,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            });
        }
        let cf = ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: this_cls,
            super_class: super_cls,
            fields,
            methods,
            ..Default::default()
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "constructs synthetic TestAgent and TestTransformer classfile bytes"
    )]
    fn build_agent_and_transformer_classes() -> Result<(Vec<u8>, Vec<u8>)> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{ClassAccessFlags, ConstantPool, Method, MethodAccessFlags};

        // Pass-through `TestTransformer implements java/lang/instrument/ClassFileTransformer`
        // returning the supplied `classfileBuffer` (slot 5) unchanged.
        let mut tcp = ConstantPool::new();
        let t_this = tcp.add_class("TestTransformer")?;
        let obj_cls = tcp.add_class("java/lang/Object")?;
        let obj_init = tcp.add_method_ref(obj_cls, "<init>", "()V")?;
        let cft_iface = tcp.add_class("java/lang/instrument/ClassFileTransformer")?;
        let t_code = tcp.add_utf8("Code")?;
        let t_init_name = tcp.add_utf8("<init>")?;
        let t_init_desc = tcp.add_utf8("()V")?;
        let t_tr_name = tcp.add_utf8("transform")?;
        let t_tr_desc = tcp.add_utf8(
            "(Ljava/lang/ClassLoader;Ljava/lang/String;Ljava/lang/Class;Ljava/security/ProtectionDomain;[B)[B",
        )?;
        let t_cf = ClassFile {
            version: JAVA_8,
            constant_pool: tcp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: t_this,
            super_class: obj_cls,
            interfaces: vec![cft_iface],
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: t_init_name,
                    descriptor_index: t_init_desc,
                    attributes: vec![Attribute::Code {
                        name_index: t_code,
                        max_stack: 2,
                        max_locals: 1,
                        code: vec![
                            Instruction::Aload_0,
                            Instruction::Invokespecial(obj_init),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: t_tr_name,
                    descriptor_index: t_tr_desc,
                    attributes: vec![Attribute::Code {
                        name_index: t_code,
                        max_stack: 2,
                        max_locals: 6,
                        code: vec![Instruction::Aload(5), Instruction::Areturn],
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        };
        let mut t_bytes = Vec::new();
        t_cf.to_bytes(&mut t_bytes)?;

        // `TestAgent` with `premain(String, Instrumentation)` and `agentmain(String, Instrumentation)`
        // that registers both a non-retransformable and a retransformable `TestTransformer`.
        let mut acp = ConstantPool::new();
        let a_this = acp.add_class("TestAgent")?;
        let a_obj = acp.add_class("java/lang/Object")?;
        let a_t = acp.add_class("TestTransformer")?;
        let a_t_init = acp.add_method_ref(a_t, "<init>", "()V")?;
        let instr_iface = acp.add_class("java/lang/instrument/Instrumentation")?;
        let add_transformer = acp.add_interface_method_ref(
            instr_iface,
            "addTransformer",
            "(Ljava/lang/instrument/ClassFileTransformer;Z)V",
        )?;
        let a_code = acp.add_utf8("Code")?;
        let a_premain = acp.add_utf8("premain")?;
        let a_agentmain = acp.add_utf8("agentmain")?;
        let a_desc = acp.add_utf8("(Ljava/lang/String;Ljava/lang/instrument/Instrumentation;)V")?;
        let register_body = vec![
            Instruction::Aload_1,
            Instruction::New(a_t),
            Instruction::Dup,
            Instruction::Invokespecial(a_t_init),
            Instruction::Iconst_0,
            Instruction::Invokeinterface(add_transformer, 3),
            Instruction::Aload_1,
            Instruction::New(a_t),
            Instruction::Dup,
            Instruction::Invokespecial(a_t_init),
            Instruction::Iconst_1,
            Instruction::Invokeinterface(add_transformer, 3),
            Instruction::Return,
        ];
        let a_cf = ClassFile {
            version: JAVA_8,
            constant_pool: acp,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            this_class: a_this,
            super_class: a_obj,
            methods: vec![
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: a_premain,
                    descriptor_index: a_desc,
                    attributes: vec![Attribute::Code {
                        name_index: a_code,
                        max_stack: 4,
                        max_locals: 2,
                        code: register_body.clone(),
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index: a_agentmain,
                    descriptor_index: a_desc,
                    attributes: vec![Attribute::Code {
                        name_index: a_code,
                        max_stack: 4,
                        max_locals: 2,
                        code: register_body,
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                },
            ],
            ..Default::default()
        };
        let mut a_bytes = Vec::new();
        a_cf.to_bytes(&mut a_bytes)?;
        Ok((a_bytes, t_bytes))
    }

    #[test]
    fn test_instrumentation_helpers() {
        assert!(is_primitive_name("int"));
        assert!(!is_primitive_name("java/lang/Object"));
        assert!(is_instrumentation_internal(
            "sun/instrument/InstrumentationImpl"
        ));
        assert!(is_instrumentation_internal(
            "java/lang/instrument/Instrumentation"
        ));
        assert!(!is_instrumentation_internal("java/lang/String"));
        assert!(parse_manifest_bool(Some(" true ")));
        assert!(!parse_manifest_bool(Some("false")));
        assert!(!parse_manifest_bool(None));
        assert_eq!(
            resolve_relative_entry(Path::new("/tmp/a/agent.jar"), "/abs.jar"),
            PathBuf::from("/abs.jar")
        );
        assert_eq!(
            resolve_relative_entry(Path::new("/tmp/a/agent.jar"), "dep.jar"),
            PathBuf::from("/tmp/a/dep.jar")
        );
        assert_eq!(
            resolve_relative_entry(Path::new("agent.jar"), "dep.jar"),
            PathBuf::from("dep.jar")
        );
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exercises agent JAR loading, transformers, class loading with instrumentation, redefinition, and retransformation"
    )]
    #[tokio::test]
    async fn test_agent_loading_transformers_redefine_and_retransform() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let tmp = tempfile::tempdir_in("/tmp").map_err(|e| InternalError(e.to_string()))?;
        #[cfg(not(target_family = "wasm"))]
        let tmp = tempfile::tempdir().map_err(|e| InternalError(e.to_string()))?;
        let (agent_bytes, trans_bytes) = build_agent_and_transformer_classes()?;
        let target_v1 = build_simple_target_class("InstrTarget", 1, false)?;
        let target_v2 = build_simple_target_class("InstrTarget", 2, false)?;
        let target_bad_schema = build_simple_target_class("InstrTarget", 1, true)?;
        let other_name = build_simple_target_class("OtherTarget", 1, false)?;

        // Build empty-manifest JAR, valid agent JAR, and extra dep JAR.
        let bad_jar_path = tmp.path().join("bad.jar");
        let bad_jar =
            build_store_jar(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\r\n\r\n")]);
        std::fs::write(&bad_jar_path, bad_jar).map_err(|e| InternalError(e.to_string()))?;

        let dep_jar_path = tmp.path().join("dep.jar");
        let dep_jar =
            build_store_jar(&[("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0\r\n\r\n")]);
        std::fs::write(&dep_jar_path, dep_jar).map_err(|e| InternalError(e.to_string()))?;

        let agent_jar_path = tmp.path().join("agent.jar");
        let manifest = b"Manifest-Version: 1.0\r\nPremain-Class: TestAgent\r\nAgent-Class: TestAgent\r\nCan-Redefine-Classes: true\r\nCan-Retransform-Classes: true\r\nCan-Set-Native-Method-Prefix: true\r\nBoot-Class-Path: dep.jar\r\nClass-Path: dep.jar\r\n\r\n";
        let agent_jar = build_store_jar(&[
            ("META-INF/MANIFEST.MF", manifest),
            ("TestAgent.class", &agent_bytes),
            ("TestTransformer.class", &trans_bytes),
        ]);
        std::fs::write(&agent_jar_path, agent_jar).map_err(|e| InternalError(e.to_string()))?;

        let memory = ristretto_classloader::Memory::new("instr-target");
        memory.add_class(&target_v1).await?;

        let vm = VM::new(
            ConfigurationBuilder::new()
                .class_path(ristretto_classloader::ClassPath::new(vec![
                    ClassPathEntry::Memory(memory),
                    ClassPathEntry::new(&agent_jar_path),
                ]))
                .interpreted(true)
                .build()?,
        )
        .await?;
        let thread = vm.primordial_thread().await?;
        let agent_path_str = agent_jar_path.to_string_lossy().into_owned();
        let bad_path_str = bad_jar_path.to_string_lossy().into_owned();

        // Error paths on `load_agent`: non-JAR directory, missing Premain-Class, missing Agent-Class.
        assert!(
            thread
                .load_agent(&tmp.path().to_string_lossy(), None, false)
                .await
                .is_err()
        );
        assert!(thread.load_agent(&bad_path_str, None, false).await.is_err());
        assert!(thread.load_agent(&bad_path_str, None, true).await.is_err());

        // Valid static (`premain`) and dynamic (`agentmain` with `=options`) agent loading!
        thread
            .load_agent(&agent_path_str, Some("staticOpt"), false)
            .await?;
        thread
            .load_agent(&format!("{agent_path_str}=dynOpt"), None, true)
            .await?;

        // Load a brand-new class through `load_class_with_instrumentation` while transformers are active!
        let loader = vm.class_loader().read().await.clone();
        let target_cls = thread
            .load_class_with_instrumentation(&loader, &JavaStr::cow_from_str("InstrTarget"))
            .await?;
        // Already-loaded fast path, array bypass, primitive bypass, and internal class bypass.
        let _ = thread
            .load_class_with_instrumentation(&loader, &JavaStr::cow_from_str("InstrTarget"))
            .await?;
        let _ = thread
            .load_class_with_instrumentation(&loader, &JavaStr::cow_from_str("[I"))
            .await?;
        let _ = thread
            .load_class_with_instrumentation(&loader, &JavaStr::cow_from_str("int"))
            .await?;
        let _ = thread
            .load_class_with_instrumentation(
                &loader,
                &JavaStr::cow_from_str("sun/instrument/InstrumentationImpl"),
            )
            .await?;

        // `find_system_loader` on bootstrap fallback.
        let boot = vm.root_class_loader().bootstrap().await?;
        let _ = find_system_loader(&boot).await;

        // `redefine_classes` & `retransform_classes` error + success paths.
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let no_cap_agent =
            mgr.register_agent("nocap.jar".to_owned(), AgentCapabilities::default(), false);
        let full_cap_agent = mgr.register_agent(
            "fullcap.jar".to_owned(),
            AgentCapabilities {
                can_redefine_classes: true,
                can_retransform_classes: true,
                can_set_native_method_prefix: true,
            },
            false,
        );

        assert!(thread.redefine_classes(999_999, vec![]).await.is_err());
        assert!(
            thread
                .redefine_classes(no_cap_agent.handle(), vec![])
                .await
                .is_err()
        );
        thread
            .redefine_classes(full_cap_agent.handle(), vec![])
            .await?;
        let int_cls = thread.class("int").await?;
        assert!(
            thread
                .redefine_classes(
                    full_cap_agent.handle(),
                    vec![(Arc::clone(&int_cls), vec![])]
                )
                .await
                .is_err()
        );
        assert!(
            thread
                .redefine_classes(
                    full_cap_agent.handle(),
                    vec![(Arc::clone(&target_cls), vec![0, 1, 2])]
                )
                .await
                .is_err()
        );
        assert!(
            thread
                .redefine_classes(
                    full_cap_agent.handle(),
                    vec![(Arc::clone(&target_cls), other_name)]
                )
                .await
                .is_err()
        );
        assert!(
            thread
                .redefine_classes(
                    full_cap_agent.handle(),
                    vec![(Arc::clone(&target_cls), target_bad_schema)]
                )
                .await
                .is_err()
        );

        // Valid redefinition updates behavior from 1 -> 2.
        assert_eq!(
            thread
                .invoke("InstrTarget", "val()I", &[] as &[Value])
                .await?,
            Some(Value::Int(1))
        );
        thread
            .redefine_classes(
                full_cap_agent.handle(),
                vec![(Arc::clone(&target_cls), target_v2)],
            )
            .await?;
        assert_eq!(
            thread
                .invoke("InstrTarget", "val()I", &[] as &[Value])
                .await?,
            Some(Value::Int(2))
        );

        // `retransform_classes`: invalid handle, missing cap, empty, primitive, valid (saved base & fallback).
        assert!(thread.retransform_classes(999_999, vec![]).await.is_err());
        assert!(
            thread
                .retransform_classes(no_cap_agent.handle(), vec![])
                .await
                .is_err()
        );
        thread
            .retransform_classes(full_cap_agent.handle(), vec![])
            .await?;
        assert!(
            thread
                .retransform_classes(full_cap_agent.handle(), vec![int_cls])
                .await
                .is_err()
        );
        thread
            .retransform_classes(full_cap_agent.handle(), vec![Arc::clone(&target_cls)])
            .await?;
        let obj_cls = thread.class("java/lang/Object").await?;
        thread
            .retransform_classes(full_cap_agent.handle(), vec![obj_cls])
            .await?;

        // Cover `java_loader_for` across Bootstrap, System (unmaterialized), and Custom loaders!
        let boot_cl = ClassLoader::new_builtin(
            ClassLoaderType::Bootstrap,
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        assert!(thread.java_loader_for(&vm, &boot_cl).await.is_null());
        let sys_cl = ClassLoader::new_builtin(
            ClassLoaderType::System,
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        assert!(!thread.java_loader_for(&vm, &sys_cl).await.is_null());
        let custom_cl = ClassLoader::new_custom(
            "instr-empty-cl",
            ristretto_classloader::ClassPath::new(Vec::new()),
        );
        assert!(thread.java_loader_for(&vm, &custom_cl).await.is_null());
        Ok(())
    }
}
