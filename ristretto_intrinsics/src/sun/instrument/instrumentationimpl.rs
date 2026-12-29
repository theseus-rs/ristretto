use ahash::AHashSet;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_21};
use ristretto_classloader::{Class, ClassLoaderType, ClassPathEntry, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{
    ClassRegistry, InstrumentationManager, JavaObject, Parameters, Result, Thread, VM,
};
use std::sync::Arc;

async fn resolve_mirror_class<T: Thread + 'static>(
    thread: &Arc<T>,
    mirror: &Value,
) -> Result<Arc<Class>> {
    let vm = thread.vm()?;
    if let Some(class) = ClassRegistry::for_vm(&*vm)?.class(mirror) {
        return Ok(class);
    }
    let name = mirror.as_object_ref()?.value("name")?.as_string()?;
    thread.class(&name).await
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.appendToClassLoaderSearch0(JLjava/lang/String;Z)V",
    Any
)]
pub async fn append_to_class_loader_search_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_boot_loader = parameters.pop_bool()?;
    let Some(jar_file_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("jarfile is null".to_string())).into());
    };
    let _agent = parameters.pop_long()?;
    let jar_path = jar_file_obj.as_reference()?.as_string()?;

    let vm = thread.vm()?;
    let root_loader = vm.class_loader().read().await.clone();
    if is_boot_loader {
        let bootstrap = root_loader.bootstrap().await?;
        bootstrap.append_class_path_entry(ClassPathEntry::new(&jar_path));
    } else {
        let mut system_loader = root_loader.clone();
        let mut current = Some(root_loader);
        while let Some(cur) = current {
            if cur.loader_type() == Some(ClassLoaderType::System) {
                system_loader = cur;
                break;
            }
            current = cur.parent().await;
        }
        system_loader.append_class_path_entry(ClassPathEntry::new(&jar_path));

        // Synchronize with the Java AppClassLoader (JDK 8 sun.misc.Launcher$AppClassLoader
        // and JDK 11+ jdk.internal.loader.ClassLoaders$AppClassLoader).
        let sys_cl = thread
            .invoke(
                "java/lang/ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?
            .unwrap_or_else(Value::null);
        if !sys_cl.is_null() {
            let sys_class = sys_cl.as_object_ref()?.class().clone();
            if let Some(method) = sys_class.method(
                "appendToClassPathForInstrumentation",
                "(Ljava/lang/String;)V",
            ) {
                let jar_val = Value::Object(Some(jar_file_obj));
                let _ = thread
                    .execute(&sys_class, &method, &[sys_cl, jar_val])
                    .await?;
            }
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.getAllLoadedClasses0(J)[Ljava/lang/Class;",
    Any
)]
pub async fn get_all_loaded_classes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _native_agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    let registry = ClassRegistry::for_vm(&*vm)?;

    let mut seen: AHashSet<usize> = AHashSet::default();
    let mut classes: Vec<Arc<Class>> = Vec::new();

    // 1. Built-in class loader hierarchy
    let mut current = Some(vm.class_loader().read().await.clone());
    while let Some(loader) = current {
        for class in loader.loaded_classes().await {
            if !class.is_primitive()
                && !class.is_hidden()
                && seen.insert(Arc::as_ptr(&class) as usize)
            {
                classes.push(class);
            }
        }
        current = loader.parent().await;
    }

    // 2. Custom class loaders
    for loader in registry.all_loaders() {
        for class in loader.loaded_classes().await {
            if !class.is_primitive()
                && !class.is_hidden()
                && seen.insert(Arc::as_ptr(&class) as usize)
            {
                classes.push(class);
            }
        }
    }

    // 3. Any additional mirrored classes (e.g. arrays)
    for class in registry.all_mirrors() {
        if !class.is_primitive() && !class.is_hidden() && seen.insert(Arc::as_ptr(&class) as usize)
        {
            classes.push(class);
        }
    }

    let mut mirrors = Vec::with_capacity(classes.len());
    for class in classes {
        mirrors.push(class.to_object(&thread).await?);
    }

    let array_class = thread.class("[Ljava/lang/Class;").await?;
    let array = Reference::try_from((array_class, mirrors))?;
    let result = Value::try_new_object_async(vm.garbage_collector(), array).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.getInitiatedClasses0(JLjava/lang/ClassLoader;)[Ljava/lang/Class;",
    Any
)]
pub async fn get_initiated_classes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class_loader_ref = parameters.pop_reference()?;
    let _agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    let registry = ClassRegistry::for_vm(&*vm)?;

    let mut seen_ids = AHashSet::default();
    let mut mirrors: Vec<Value> = Vec::new();

    let loader_val = Value::Object(class_loader_ref);
    let native_loader = ClassRegistry::loader(&*thread, &loader_val).await?;
    for class in native_loader
        .loaded_classes()
        .await
        .into_iter()
        .chain(native_loader.initiated_classes())
    {
        if class.is_primitive() || class.is_hidden() {
            continue;
        }
        let mirror = class.to_object(&thread).await?;
        if let Value::Object(Some(obj)) = &mirror
            && seen_ids.insert(obj.identity())
        {
            mirrors.push(mirror);
        }
    }

    if !loader_val.is_null() {
        for mirror in registry.initiated_classes_for(&loader_val) {
            let Some(class) = registry.class(&mirror) else {
                continue;
            };
            if class.is_primitive() || class.is_hidden() {
                continue;
            }
            if let Value::Object(Some(obj)) = &mirror
                && seen_ids.insert(obj.identity())
            {
                mirrors.push(mirror);
            }
        }
    }

    let array_class = thread.class("[Ljava/lang/Class;").await?;
    let array = Reference::try_from((array_class, mirrors))?;
    let result = Value::try_new_object_async(vm.garbage_collector(), array).await?;
    Ok(Some(result))
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.getObjectSize0(JLjava/lang/Object;)J",
    Any
)]
pub fn get_object_size_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(object_to_size) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some(
            "null passed as 'objectToSize' in getObjectSize".to_string(),
        ))
        .into());
    };
    let _agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let type_id = object_to_size.type_id();
    let aux = u32::try_from(object_to_size.array_length()).unwrap_or(u32::MAX);
    let size = gc
        .types()
        .get(type_id)
        .map_or(ristretto_gc::HEADER_SIZE, |desc| desc.total_alloc_size(aux));
    Ok(Some(Value::Long(i64::try_from(size)?)))
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.isModifiableClass0(JLjava/lang/Class;)Z",
    Any
)]
pub fn is_modifiable_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(clazz) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("class is null".to_string())).into());
    };
    let _agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    let mirror = Value::Object(Some(clazz));
    let modifiable = if let Some(class) = ClassRegistry::for_vm(&*vm)?.class(&mirror) {
        !(class.is_primitive() || class.is_array() || class.is_hidden())
    } else {
        // Fallback for synthetic test mirrors not registered in ClassRegistry.
        let name = mirror
            .as_object_ref()?
            .value("name")
            .ok()
            .and_then(|v| v.as_string().ok())
            .unwrap_or_default();
        !name.is_empty()
            && !name.starts_with('[')
            && !matches!(
                name.as_str(),
                "boolean"
                    | "byte"
                    | "char"
                    | "double"
                    | "float"
                    | "int"
                    | "long"
                    | "short"
                    | "void"
            )
    };
    Ok(Some(Value::from(modifiable)))
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.isRetransformClassesSupported0(J)Z",
    Any
)]
pub fn is_retransform_classes_supported_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    let supported = InstrumentationManager::try_for_vm(&*vm)
        .and_then(|mgr| mgr.agent(native_agent))
        .is_some_and(|agent| agent.capabilities().can_retransform_classes);
    Ok(Some(Value::from(supported)))
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.jarFile(J)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn jar_file<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let native_agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    let jar_path = InstrumentationManager::try_for_vm(&*vm)
        .and_then(|mgr| mgr.agent(native_agent))
        .map(|agent| agent.jar_path().to_string());
    let value = match jar_path {
        Some(path) => path.to_object(&thread).await?,
        None => Value::Object(None),
    };
    Ok(Some(value))
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.loadAgent0(Ljava/lang/String;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn load_agent_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(jarfile) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("jarfile is null".to_string())).into());
    };
    let path = jarfile.as_reference()?.as_string()?;
    thread.load_agent(&path, None, true).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.redefineClasses0(J[Ljava/lang/instrument/ClassDefinition;)V",
    Any
)]
pub async fn redefine_classes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(definitions_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("definitions is null".to_string())).into());
    };
    let native_agent = parameters.pop_long()?;

    let elements: Vec<Value> = definitions_ref.as_class_vec_ref()?.1.clone();
    let mut definitions: Vec<(Arc<Class>, Vec<u8>)> = Vec::with_capacity(elements.len());

    for element in elements {
        if element.is_null() {
            return Err(NullPointerException(Some("ClassDefinition is null".to_string())).into());
        }
        let (class_mirror, class_file_val) = {
            let obj = element.as_object_ref()?;
            (obj.value("mClass")?, obj.value("mClassFile")?)
        };
        if class_mirror.is_null() || class_file_val.is_null() {
            return Err(NullPointerException(Some(
                "ClassDefinition mClass or mClassFile is null".to_string(),
            ))
            .into());
        }
        let class = resolve_mirror_class(&thread, &class_mirror).await?;
        let bytes: Vec<u8> = {
            let byte_vec = class_file_val.as_byte_vec_ref()?;
            byte_vec.iter().map(|&b| b.to_ne_bytes()[0]).collect()
        };
        definitions.push((class, bytes));
    }

    thread.redefine_classes(native_agent, definitions).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.retransformClasses0(J[Ljava/lang/Class;)V",
    Any
)]
pub async fn retransform_classes_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(classes_ref) = parameters.pop_reference()? else {
        return Err(NullPointerException(Some("classes is null".to_string())).into());
    };
    let agent = parameters.pop_long()?;

    let elements: Vec<Value> = classes_ref.as_class_vec_ref()?.1.clone();
    let mut classes: Vec<Arc<Class>> = Vec::with_capacity(elements.len());
    for element in elements {
        if element.is_null() {
            return Err(NullPointerException(Some("class is null".to_string())).into());
        }
        let class = resolve_mirror_class(&thread, &element).await?;
        classes.push(class);
    }

    thread.retransform_classes(agent, classes).await?;
    Ok(None)
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.setHasRetransformableTransformers(JZ)V",
    Any
)]
pub fn set_has_retransformable_transformers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let has = parameters.pop_bool()?;
    let native_agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    InstrumentationManager::for_vm(&*vm)?.set_has_retransformable_transformers(native_agent, has);
    Ok(None)
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.setHasTransformers(JZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_has_transformers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let has = parameters.pop_bool()?;
    let native_agent = parameters.pop_long()?;
    let vm = thread.vm()?;
    InstrumentationManager::for_vm(&*vm)?.set_has_transformers(native_agent, has);
    Ok(None)
}

#[intrinsic_method(
    "sun/instrument/InstrumentationImpl.setNativeMethodPrefixes(J[Ljava/lang/String;Z)V",
    Any
)]
pub fn set_native_method_prefixes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_retransformable = parameters.pop_bool()?;
    let prefix_array = parameters.pop_reference()?;
    let agent = parameters.pop_long()?;

    let mut prefixes = Vec::new();
    if let Some(arr) = prefix_array {
        for elem in &arr.as_class_vec_ref()?.1 {
            if !elem.is_null() {
                prefixes.push(elem.as_string()?);
            }
        }
    }

    let vm = thread.vm()?;
    InstrumentationManager::for_vm(&*vm)?.set_native_method_prefixes(
        agent,
        is_retransformable,
        prefixes,
    );
    thread.invalidate_method_caches()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::AgentCapabilities;

    #[tokio::test]
    async fn test_load_agent_0_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = load_agent_0(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_has_transformers() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let mgr = InstrumentationManager::for_vm(&*vm).expect("mgr");
        let entry = mgr.register_agent("a.jar".to_string(), AgentCapabilities::default(), false);
        assert!(!mgr.has_active_transformers());
        set_has_transformers(
            thread.clone(),
            Parameters::new(vec![Value::Long(entry.handle()), Value::from(true)]),
        )
        .expect("set true");
        assert!(mgr.has_active_transformers());
        set_has_transformers(
            thread,
            Parameters::new(vec![Value::Long(entry.handle()), Value::from(false)]),
        )
        .expect("set false");
        assert!(!mgr.has_active_transformers());
    }

    #[tokio::test]
    async fn test_jar_file() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let mgr = InstrumentationManager::for_vm(&*vm).expect("mgr");
        let entry = mgr.register_agent(
            "/tmp/test-agent.jar".to_string(),
            AgentCapabilities::default(),
            false,
        );
        let result = jar_file(thread, Parameters::new(vec![Value::Long(entry.handle())]))
            .await
            .expect("jar_file")
            .expect("value");
        assert_eq!(result.as_string().expect("str"), "/tmp/test-agent.jar");
    }

    #[tokio::test]
    async fn test_append_to_class_loader_search_0_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = append_to_class_loader_search_0(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::from(false),
            ]),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_all_loaded_classes_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_all_loaded_classes_0(thread, Parameters::new(vec![Value::Long(0)]))
            .await
            .expect("loaded classes")
            .expect("array");
        assert!(!result.is_null());
    }

    #[tokio::test]
    async fn test_get_initiated_classes_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_initiated_classes_0(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )
        .await
        .expect("initiated classes")
        .expect("array");
        assert!(!result.is_null());
    }

    #[tokio::test]
    async fn test_get_object_size_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let obj = "hello".to_object(&thread).await.expect("string");
        let result = get_object_size_0(thread, Parameters::new(vec![Value::Long(0), obj]))
            .expect("size")
            .expect("long");
        let Value::Long(size) = result else {
            panic!("expected long");
        };
        assert!(size >= i64::try_from(ristretto_gc::HEADER_SIZE).expect("header"));
    }

    #[tokio::test]
    async fn test_is_modifiable_class_0() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let obj_class = thread
            .class("java/lang/Object")
            .await
            .expect("Object")
            .to_object(&thread)
            .await
            .expect("mirror");
        let res = is_modifiable_class_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), obj_class]),
        )
        .expect("ok")
        .expect("bool");
        assert_eq!(res, Value::Int(1));

        let arr_class = thread
            .class("[I")
            .await
            .expect("[I")
            .to_object(&thread)
            .await
            .expect("mirror");
        let res = is_modifiable_class_0(thread, Parameters::new(vec![Value::Long(0), arr_class]))
            .expect("ok")
            .expect("bool");
        assert_eq!(res, Value::Int(0));
    }

    #[tokio::test]
    async fn test_is_retransform_classes_supported_0() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let mgr = InstrumentationManager::for_vm(&*vm).expect("mgr");
        let entry = mgr.register_agent(
            "retransform.jar".to_string(),
            AgentCapabilities {
                can_retransform_classes: true,
                ..AgentCapabilities::default()
            },
            false,
        );
        let result = is_retransform_classes_supported_0(
            thread,
            Parameters::new(vec![Value::Long(entry.handle())]),
        )
        .expect("ok")
        .expect("bool");
        assert_eq!(result, Value::Int(1));
    }

    #[tokio::test]
    async fn test_redefine_classes_0_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = redefine_classes_0(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_retransform_classes_0_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = retransform_classes_0(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None)]),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_has_retransformable_transformers() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let mgr = InstrumentationManager::for_vm(&*vm).expect("mgr");
        let entry = mgr.register_agent("b.jar".to_string(), AgentCapabilities::default(), false);
        set_has_retransformable_transformers(
            thread,
            Parameters::new(vec![Value::Long(entry.handle()), Value::from(true)]),
        )
        .expect("ok");
        assert!(entry.has_retransformable_transformers());
        assert!(mgr.has_active_transformers());
    }

    #[tokio::test]
    async fn test_set_native_method_prefixes() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let mgr = InstrumentationManager::for_vm(&*vm).expect("mgr");
        let entry = mgr.register_agent("c.jar".to_string(), AgentCapabilities::default(), false);
        let str_arr_class = thread.class("[Ljava/lang/String;").await.expect("arr");
        let p = "wrap_".to_object(&thread).await.expect("str");
        let arr = Reference::try_from((str_arr_class, vec![p])).expect("ref");
        let arr_val = Value::try_new_object_async(vm.garbage_collector(), arr)
            .await
            .expect("val");
        set_native_method_prefixes(
            thread,
            Parameters::new(vec![
                Value::Long(entry.handle()),
                arr_val,
                Value::from(false),
            ]),
        )
        .expect("ok");
        assert!(mgr.has_native_prefixes());
        assert_eq!(mgr.all_native_method_prefixes(), vec!["wrap_".to_string()]);
    }

    #[tokio::test]
    async fn test_resolve_mirror_class_registered_and_synthetic() -> Result<()> {
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        let str_class = thread.class("java/lang/String").await?;
        let mirror = str_class.to_object(&thread).await?;
        let resolved = resolve_mirror_class(&thread, &mirror).await?;
        assert_eq!("java/lang/String", resolved.name());

        // Synthetic java.lang.Class mirror not registered in ClassRegistry
        let class_cls = thread.class("java/lang/Class").await?;
        let mut synth = Object::new(class_cls)?;
        let name_val = "java/lang/Object".to_object(&thread).await?;
        let _ = synth.set_value("name", name_val);
        let synth_val = Value::from_object(vm.garbage_collector(), synth);
        let fallback = resolve_mirror_class(&thread, &synth_val).await?;
        assert_eq!("java/lang/Object", fallback.name());
        Ok(())
    }

    #[tokio::test]
    async fn test_append_to_class_loader_search_boot_and_system() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let temp_jar = tempfile::Builder::new()
            .suffix(".jar")
            .tempfile_in(crate::properties::host_temp_dir())?;
        let jar_path = temp_jar.path().to_string_lossy().into_owned();

        let boot_str = jar_path.clone().to_object(&thread).await?;
        let res = append_to_class_loader_search_0(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), boot_str, Value::from(true)]),
        )
        .await?;
        assert!(res.is_none());

        let sys_str = jar_path.to_object(&thread).await?;
        let res = append_to_class_loader_search_0(
            thread,
            Parameters::new(vec![Value::Long(0), sys_str, Value::from(false)]),
        )
        .await?;
        assert!(res.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_all_loaded_and_initiated_classes_with_custom_loader() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Version};
        use ristretto_classloader::{Class, Object};

        let (vm, thread) = crate::test::thread().await?;
        let registry = ClassRegistry::for_vm(&*vm)?;

        // Ensure an array mirror is present in registry.all_mirrors()
        let arr_cls = thread.class("[I").await?;
        let _ = arr_cls.to_object(&thread).await?;

        // Create a custom Java ClassLoader instance and register a class in its native loader
        let cl_cls = thread.class("java/lang/ClassLoader").await?;
        let custom_cl_val = Value::from_object(vm.garbage_collector(), Object::new(cl_cls)?);
        let custom_native = ClassRegistry::loader(&*thread, &custom_cl_val).await?;

        let mut cp = ConstantPool::default();
        let this_idx = cp.add_class("CustomInstrumentLoaded")?;
        let super_idx = cp.add_class("java/lang/Object")?;
        let cf = ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_idx,
            super_class: super_idx,
            ..ClassFile::default()
        };
        let custom_class = Class::from(Some(Arc::downgrade(&custom_native)), cf)?;
        custom_native.register(custom_class).await?;

        // Record initiated classes on the custom loader: normal class, primitive class,
        // and an unregistered synthetic mirror.
        let obj_mirror = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let int_mirror = thread.class("int").await?.to_object(&thread).await?;
        let class_cls = thread.class("java/lang/Class").await?;
        let unregistered_mirror =
            Value::from_object(vm.garbage_collector(), Object::new(class_cls)?);

        registry.register_initiated_class(
            vm.garbage_collector(),
            &custom_cl_val,
            "java/lang/Object",
            &obj_mirror,
        );
        registry.register_initiated_class(
            vm.garbage_collector(),
            &custom_cl_val,
            "int",
            &int_mirror,
        );
        registry.register_initiated_class(
            vm.garbage_collector(),
            &custom_cl_val,
            "unregistered",
            &unregistered_mirror,
        );

        let all = get_all_loaded_classes_0(thread.clone(), Parameters::new(vec![Value::Long(0)]))
            .await?
            .expect("Class[]");
        assert!(!all.is_null());

        let init =
            get_initiated_classes_0(thread, Parameters::new(vec![Value::Long(0), custom_cl_val]))
                .await?
                .expect("Class[]");
        assert!(!init.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_object_size_null_and_modifiable_synthetic_mirrors() -> Result<()> {
        use ristretto_classloader::Object;

        let (vm, thread) = crate::test::thread().await?;
        assert!(
            get_object_size_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Object(None)]),
            )
            .is_err()
        );
        assert!(
            is_modifiable_class_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Object(None)]),
            )
            .is_err()
        );

        let class_cls = thread.class("java/lang/Class").await?;
        for (name, expected) in [
            ("java.lang.String", 1),
            ("[Ljava.lang.Object;", 0),
            ("int", 0),
            ("", 0),
        ] {
            let mut synth = Object::new(class_cls.clone())?;
            let name_val = name.to_object(&thread).await?;
            let _ = synth.set_value("name", name_val);
            let mirror = Value::from_object(vm.garbage_collector(), synth);
            let res = is_modifiable_class_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), mirror]),
            )?
            .expect("bool");
            assert_eq!(Value::Int(expected), res);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_jar_file_missing_load_agent_error_and_null_prefixes() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let missing = jar_file(thread.clone(), Parameters::new(vec![Value::Long(999_999)]))
            .await?
            .expect("value");
        assert!(missing.is_null());

        let bad_jar = "/nonexistent/agent-does-not-exist.jar"
            .to_object(&thread)
            .await?;
        assert!(
            load_agent_0(thread.clone(), Parameters::new(vec![bad_jar]))
                .await
                .is_err()
        );

        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let entry = mgr.register_agent("p.jar".to_string(), AgentCapabilities::default(), false);
        set_native_method_prefixes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(entry.handle()),
                Value::Object(None),
                Value::from(true),
            ]),
        )?;
        let str_arr_class = thread.class("[Ljava/lang/String;").await?;
        let arr = Reference::try_from((str_arr_class, vec![Value::Object(None)]))?;
        let arr_val = Value::try_new_object_async(vm.garbage_collector(), arr).await?;
        set_native_method_prefixes(
            thread,
            Parameters::new(vec![
                Value::Long(entry.handle()),
                arr_val,
                Value::from(true),
            ]),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_redefine_classes_paths() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Version};
        use ristretto_classloader::{Class, Object};

        let (vm, thread) = crate::test::thread().await?;
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let entry = mgr.register_agent(
            "redef.jar".to_string(),
            AgentCapabilities {
                can_redefine_classes: true,
                ..AgentCapabilities::default()
            },
            false,
        );
        let def_arr_cls = thread
            .class("[Ljava/lang/instrument/ClassDefinition;")
            .await?;
        let def_cls = thread.class("java/lang/instrument/ClassDefinition").await?;
        let gc = vm.garbage_collector();

        // Null element and ClassDefinition with null fields both throw NPE
        let null_fields_def = Value::from_object(gc, Object::new(def_cls.clone())?);
        for elem in [Value::Object(None), null_fields_def] {
            let arr = Value::try_new_object_async(
                gc,
                Reference::try_from((def_arr_cls.clone(), vec![elem]))?,
            )
            .await?;
            assert!(
                redefine_classes_0(
                    thread.clone(),
                    Parameters::new(vec![Value::Long(entry.handle()), arr])
                )
                .await
                .is_err()
            );
        }

        // Valid ClassDefinition with synthetic class bytes
        let mut cp = ConstantPool::default();
        let this_idx = cp.add_class("RedefineTarget")?;
        let super_idx = cp.add_class("java/lang/Object")?;
        let cf = ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_idx,
            super_class: super_idx,
            ..ClassFile::default()
        };
        let mut raw_bytes = Vec::new();
        cf.to_bytes(&mut raw_bytes)?;
        let signed_bytes: Vec<i8> = raw_bytes.iter().map(|&b| i8::from_ne_bytes([b])).collect();
        let loader = vm.class_loader().read().await.clone();
        let target_cls = Class::from(Some(Arc::downgrade(&loader)), cf)?;
        loader.register(target_cls.clone()).await?;

        let mut valid_def = Object::new(def_cls)?;
        let _ = valid_def.set_value("mClass", target_cls.to_object(&thread).await?);
        let _ = valid_def.set_value(
            "mClassFile",
            Value::new_object(gc, Reference::from(signed_bytes)),
        );
        let valid_arr = Value::try_new_object_async(
            gc,
            Reference::try_from((def_arr_cls, vec![Value::from_object(gc, valid_def)]))?,
        )
        .await?;
        redefine_classes_0(
            thread,
            Parameters::new(vec![Value::Long(entry.handle()), valid_arr]),
        )
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn test_retransform_classes_paths() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let mgr = InstrumentationManager::for_vm(&*vm)?;
        let entry = mgr.register_agent(
            "retrans.jar".to_string(),
            AgentCapabilities {
                can_retransform_classes: true,
                ..AgentCapabilities::default()
            },
            false,
        );
        let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let null_cls_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((cls_arr_cls.clone(), vec![Value::Object(None)]))?,
        )
        .await?;
        assert!(
            retransform_classes_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(entry.handle()), null_cls_arr]),
            )
            .await
            .is_err()
        );

        let target_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let valid_cls_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((cls_arr_cls, vec![target_mirror]))?,
        )
        .await?;
        retransform_classes_0(
            thread,
            Parameters::new(vec![Value::Long(entry.handle()), valid_cls_arr]),
        )
        .await?;
        Ok(())
    }
}
