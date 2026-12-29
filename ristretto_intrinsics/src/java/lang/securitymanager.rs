use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classfile::{JAVA_8, JAVA_21, JavaStr};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Frame, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

fn is_skipped_reflection_class(class_name: &str) -> bool {
    class_name.starts_with("jdk/internal/reflect/") || class_name.starts_with("sun/reflect/")
}

fn is_security_manager_helper(class_name: &str, method_name: &str) -> bool {
    class_name == "java/lang/SecurityManager"
        && matches!(
            method_name,
            "classDepth"
                | "inClass"
                | "classLoaderDepth"
                | "classLoaderDepth0"
                | "currentClassLoader"
                | "currentClassLoader0"
                | "currentLoadedClass"
                | "currentLoadedClass0"
                | "inClassLoader"
                | "getClassContext"
        )
}

async fn resolve_class_loader<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
) -> Result<Value> {
    if let Some(class_mirror) = class.object()? {
        return Ok(class_mirror.as_object_ref()?.value("classLoader")?);
    }
    if let Some(loader) = class.class_loader()? {
        if loader.name() == "bootstrap" {
            return Ok(Value::Object(None));
        }
        if let Some(loader_obj) = loader.object().await {
            return Ok(loader_obj);
        }
        let class_mirror = class.to_object(thread).await?;
        return Ok(class_mirror.as_object_ref()?.value("classLoader")?);
    }
    Ok(Value::Object(None))
}

/// Returns `true` if `loader` is `null` (bootstrap), `ClassLoader.getSystemClassLoader()`
/// (`ClassLoader.scl`), or an ancestor of the system class loader (e.g. `ExtClassLoader`).
///
/// Per the Java 8 `SecurityManager.currentClassLoader()` specification and `HotSpot`'s
/// `JVM_CurrentClassLoader` / `JVM_CurrentLoadedClass` / `JVM_ClassLoaderDepth`, these
/// built-in loaders are skipped when locating the most recent user-defined class loader frame.
async fn is_system_or_ancestor_loader<T: Thread + 'static>(
    thread: &Arc<T>,
    loader: &Value,
) -> bool {
    let Value::Object(Some(candidate)) = loader else {
        return true;
    };
    let Ok(vm) = thread.vm() else {
        return false;
    };
    let root = vm.class_loader().read().await.clone();
    let Ok(cl_name) = JavaStr::try_from_str("java/lang/ClassLoader") else {
        return false;
    };
    let Some(cl_class) = root.find_loaded(cl_name).await else {
        return false;
    };
    let Ok(mut current) = cl_class.static_value("scl") else {
        return false;
    };
    while let Value::Object(Some(sys_obj)) = &current {
        if sys_obj.ptr_eq(candidate) {
            return true;
        }
        let next = current
            .as_object_ref()
            .ok()
            .and_then(|obj| obj.value("parent").ok())
            .unwrap_or_else(Value::null);
        current = next;
    }
    false
}

async fn find_current_loaded_frame<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Option<(usize, Arc<Class>, Value)>> {
    let frames = thread.frames().await?;
    let privileged_depth = thread.innermost_privileged_frame_depth();
    let mut depth = 0usize;
    for (idx, frame) in frames.iter().enumerate().rev() {
        let class = frame.class();
        let class_name = class.name();
        let method_name = frame.method().name();
        if is_skipped_reflection_class(class_name)
            || is_security_manager_helper(class_name, method_name)
        {
            continue;
        }
        if class_name == "java/security/AccessController" && method_name.starts_with("doPrivileged")
        {
            break;
        }
        let loader = resolve_class_loader(thread, class).await?;
        if !is_system_or_ancestor_loader(thread, &loader).await {
            return Ok(Some((depth + 1, class.clone(), loader)));
        }
        // Stop after checking the caller frame of a native `doPrivileged` boundary (which sits
        // immediately below `privileged_depth`).
        if let Some(pf_depth) = privileged_depth
            && idx < pf_depth
        {
            break;
        }
        depth += 1;
    }
    Ok(None)
}

#[intrinsic_method(
    "java/lang/SecurityManager.classDepth(Ljava/lang/String;)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn class_depth<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_ref = parameters.pop_reference()?;
    let _this = parameters.pop_reference().ok();
    let Some(name_obj) = name_ref else {
        return Ok(Some(Value::Int(-1)));
    };
    let target_name = Value::Object(Some(name_obj)).as_string()?.replace('.', "/");
    let frames = thread.frames().await?;
    let mut depth = 0usize;
    for frame in frames.iter().rev() {
        let class = frame.class();
        let class_name = class.name();
        if is_skipped_reflection_class(class_name)
            || (class_name == "java/lang/SecurityManager" && frame.method().name() == "classDepth")
        {
            continue;
        }
        if class_name == target_name {
            let depth_i32 = i32::try_from(depth)?;
            return Ok(Some(Value::Int(depth_i32)));
        }
        depth += 1;
    }
    Ok(Some(Value::Int(-1)))
}

#[intrinsic_method(
    "java/lang/SecurityManager.classLoaderDepth0()I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn class_loader_depth_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop_reference().ok();
    let depth = match find_current_loaded_frame(&thread).await? {
        Some((depth, _, _)) => i32::try_from(depth)?,
        None => -1,
    };
    Ok(Some(Value::Int(depth)))
}

#[intrinsic_method(
    "java/lang/SecurityManager.currentClassLoader0()Ljava/lang/ClassLoader;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn current_class_loader_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop_reference().ok();
    let loader = match find_current_loaded_frame(&thread).await? {
        Some((_, _, loader)) => loader,
        None => Value::Object(None),
    };
    Ok(Some(loader))
}

#[intrinsic_method(
    "java/lang/SecurityManager.currentLoadedClass0()Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn current_loaded_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop_reference().ok();
    let class_obj = match find_current_loaded_frame(&thread).await? {
        Some((_, class, _)) => class.to_object(&thread).await?,
        None => Value::Object(None),
    };
    Ok(Some(class_obj))
}

#[intrinsic_method(
    "java/lang/SecurityManager.getClassContext()[Ljava/lang/Class;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn get_class_context<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = thread.frames().await?;
    let mut classes = Vec::with_capacity(frames.len());
    for frame in frames.iter().rev() {
        let class = frame.class();
        let class_name = class.name();
        if (class_name == "java/lang/SecurityManager" && frame.method().name() == "getClassContext")
            || is_skipped_reflection_class(class_name)
        {
            continue;
        }
        let class_object = class.to_object(&thread).await?;
        classes.push(class_object);
    }
    let class_array_class = thread.class("[Ljava/lang/Class;").await?;
    let vm = thread.vm()?;
    let reference = Reference::try_from((class_array_class, classes))?;
    let value = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_class_depth() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let null_result =
            class_depth(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(null_result, Some(Value::Int(-1)));

        let target = "java.lang.String".to_object(&thread).await?;
        let missing = class_depth(thread, Parameters::new(vec![target])).await?;
        assert_eq!(missing, Some(Value::Int(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_class_loader_depth_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = class_loader_depth_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Int(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_current_class_loader_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = current_class_loader_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_current_loaded_class_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = current_loaded_class_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_class_context() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = get_class_context(thread, Parameters::default()).await?;
        let array = result.expect("class array");
        let guard = array.as_reference()?;
        let (_class, elements) = guard.as_class_vec_ref()?;
        assert_eq!(elements, [] as [Value; 0]);
        Ok(())
    }

    #[test]
    fn test_helper_predicates() {
        assert!(is_skipped_reflection_class(
            "jdk/internal/reflect/NativeMethodAccessorImpl"
        ));
        assert!(is_skipped_reflection_class(
            "sun/reflect/GeneratedMethodAccessor1"
        ));
        assert!(!is_skipped_reflection_class("java/lang/String"));

        assert!(is_security_manager_helper(
            "java/lang/SecurityManager",
            "classDepth"
        ));
        assert!(is_security_manager_helper(
            "java/lang/SecurityManager",
            "getClassContext"
        ));
        assert!(!is_security_manager_helper(
            "java/lang/SecurityManager",
            "checkRead"
        ));
        assert!(!is_security_manager_helper(
            "java/lang/Object",
            "classDepth"
        ));
    }

    fn build_simple_class(
        class_name: &str,
        methods: Vec<(
            &str,
            &str,
            Vec<ristretto_classfile::attributes::Instruction>,
            ristretto_classfile::ConstantPool<'static>,
        )>,
        loader: Option<&Arc<ristretto_classloader::ClassLoader>>,
    ) -> Result<Arc<Class>> {
        let mut cp = methods
            .first()
            .map_or_else(Default::default, |(_, _, _, p)| p.clone());
        let this_class = cp.add_class(class_name)?;
        let super_class = cp.add_class("java/lang/Object")?;
        let code_name = cp.add_utf8("Code")?;
        let mut cf_methods = Vec::with_capacity(methods.len());
        for (name, desc, code, _) in methods {
            let name_index = cp.add_utf8(name)?;
            let descriptor_index = cp.add_utf8(desc)?;
            cf_methods.push(ristretto_classfile::Method {
                access_flags: ristretto_classfile::MethodAccessFlags::PUBLIC
                    | ristretto_classfile::MethodAccessFlags::STATIC,
                name_index,
                descriptor_index,
                attributes: vec![ristretto_classfile::attributes::Attribute::Code {
                    name_index: code_name,
                    max_stack: 8,
                    max_locals: 8,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            });
        }
        let class_file = ristretto_classfile::ClassFile {
            version: JAVA_8,
            constant_pool: cp,
            access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
            this_class,
            super_class,
            methods: cf_methods,
            ..Default::default()
        };
        let weak_loader = loader.map(Arc::downgrade);
        Ok(Class::from(weak_loader, class_file)?)
    }

    #[tokio::test]
    async fn test_resolve_class_loader_and_system_loader_checks() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let boot_loader = vm.class_loader().read().await.bootstrap().await?;

        // Class with cached mirror object
        let str_class = thread.class("java/lang/String").await?;
        let _ = str_class.to_object(&thread).await?;
        assert!(resolve_class_loader(&thread, &str_class).await?.is_null());

        // Class with no loader (None)
        let detached = build_simple_class("com/test/Detached", Vec::new(), None)?;
        assert!(resolve_class_loader(&thread, &detached).await?.is_null());

        // Class with bootstrap loader and no mirror yet
        let boot_syn = build_simple_class("com/test/BootSyn", Vec::new(), Some(&boot_loader))?;
        assert!(resolve_class_loader(&thread, &boot_syn).await?.is_null());

        // Custom loader with Java ClassLoader object attached
        let cl_class = thread.class("java/lang/ClassLoader").await?;
        let custom_obj = Value::from_object(
            vm.garbage_collector(),
            ristretto_classloader::Object::new(cl_class.clone())?,
        );
        let custom_loader = ristretto_classloader::ClassLoader::new(
            "custom-test",
            ristretto_classloader::ClassPath::from(&[] as &[&str]),
        );
        custom_loader.set_object(Some(custom_obj.clone())).await;
        let custom_cls = build_simple_class("com/test/Custom1", Vec::new(), Some(&custom_loader))?;
        assert!(!resolve_class_loader(&thread, &custom_cls).await?.is_null());

        // Custom loader without Java object attached (falls back to class.to_object)
        let bare_loader = ristretto_classloader::ClassLoader::new(
            "bare-test",
            ristretto_classloader::ClassPath::from(&[] as &[&str]),
        );
        let bare_cls = build_simple_class("com/test/Custom2", Vec::new(), Some(&bare_loader))?;
        let _ = resolve_class_loader(&thread, &bare_cls).await?;

        // is_system_or_ancestor_loader checks
        assert!(is_system_or_ancestor_loader(&thread, &Value::Object(None)).await);
        let get_scl = cl_class
            .method("getSystemClassLoader", "()Ljava/lang/ClassLoader;")
            .expect("getSystemClassLoader");
        let scl = thread
            .execute(&cl_class, &get_scl, &[] as &[Value])
            .await?
            .expect("scl");
        assert!(is_system_or_ancestor_loader(&thread, &scl).await);
        assert!(!is_system_or_ancestor_loader(&thread, &custom_obj).await);
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    async fn build_test_sm<T: Thread + 'static>(
        thread: &Arc<T>,
        boot: &Arc<ristretto_classloader::ClassLoader>,
    ) -> Result<(Arc<Class>, Value)> {
        use ristretto_classfile::attributes::{Attribute, Instruction};

        let sm_base = thread.class("java/lang/SecurityManager").await?;
        let mut cp = ristretto_classfile::ConstantPool::default();
        let this_c = cp.add_class("com/test/TestSM")?;
        let sup_c = cp.add_class("java/lang/SecurityManager")?;
        let code_name = cp.add_utf8("Code")?;
        let m_depth = cp.add_method_ref(sup_c, "classDepth", "(Ljava/lang/String;)I")?;
        let m_ld = cp.add_method_ref(sup_c, "classLoaderDepth", "()I")?;
        let m_cl = cp.add_method_ref(sup_c, "currentClassLoader", "()Ljava/lang/ClassLoader;")?;
        let m_cur_cls = cp.add_method_ref(sup_c, "currentLoadedClass", "()Ljava/lang/Class;")?;
        let m_ctx = cp.add_method_ref(sup_c, "getClassContext", "()[Ljava/lang/Class;")?;
        let se_c = cp.add_class("java/lang/SecurityException")?;
        let se_init = cp.add_method_ref(se_c, ristretto_classfile::CONSTRUCTOR_NAME, "()V")?;
        let specs = [
            (
                "depth",
                "(Ljava/lang/String;)I",
                vec![
                    Instruction::Aload_0,
                    Instruction::Aload_1,
                    Instruction::Invokevirtual(m_depth),
                    Instruction::Ireturn,
                ],
            ),
            (
                "loaderDepth",
                "()I",
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(m_ld),
                    Instruction::Ireturn,
                ],
            ),
            (
                "curLoader",
                "()Ljava/lang/ClassLoader;",
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(m_cl),
                    Instruction::Areturn,
                ],
            ),
            (
                "curClass",
                "()Ljava/lang/Class;",
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(m_cur_cls),
                    Instruction::Areturn,
                ],
            ),
            (
                "ctx",
                "()[Ljava/lang/Class;",
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(m_ctx),
                    Instruction::Areturn,
                ],
            ),
            (
                "checkPermission",
                "(Ljava/security/Permission;)V",
                vec![
                    Instruction::New(se_c),
                    Instruction::Dup,
                    Instruction::Invokespecial(se_init),
                    Instruction::Athrow,
                ],
            ),
        ];
        let mut methods = Vec::with_capacity(specs.len());
        for (name, desc, code) in specs {
            let name_index = cp.add_utf8(name)?;
            let descriptor_index = cp.add_utf8(desc)?;
            methods.push(ristretto_classfile::Method {
                access_flags: ristretto_classfile::MethodAccessFlags::PUBLIC,
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 4,
                    max_locals: 4,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            });
        }
        let cls = Class::from(
            Some(Arc::downgrade(boot)),
            ristretto_classfile::ClassFile {
                version: JAVA_8,
                constant_pool: cp,
                access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
                this_class: this_c,
                super_class: sup_c,
                methods,
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(sm_base))?;
        boot.register(cls.clone()).await?;
        let obj = Value::from_object(
            thread.vm()?.garbage_collector(),
            ristretto_classloader::Object::new(cls.clone())?,
        );
        Ok((cls, obj))
    }

    async fn build_caller_for_sm(
        class_name: &str,
        loader: &Arc<ristretto_classloader::ClassLoader>,
    ) -> Result<Arc<Class>> {
        use ristretto_classfile::attributes::Instruction;

        let mut cp = ristretto_classfile::ConstantPool::default();
        let tsm = cp.add_class("com/test/TestSM")?;
        let m_depth = cp.add_method_ref(tsm, "depth", "(Ljava/lang/String;)I")?;
        let m_ld = cp.add_method_ref(tsm, "loaderDepth", "()I")?;
        let m_cl = cp.add_method_ref(tsm, "curLoader", "()Ljava/lang/ClassLoader;")?;
        let m_cur_cls = cp.add_method_ref(tsm, "curClass", "()Ljava/lang/Class;")?;
        let m_ctx = cp.add_method_ref(tsm, "ctx", "()[Ljava/lang/Class;")?;
        let caller = build_simple_class(
            class_name,
            vec![
                (
                    "callDepth",
                    "(Lcom/test/TestSM;Ljava/lang/String;)I",
                    vec![
                        Instruction::Aload_0,
                        Instruction::Aload_1,
                        Instruction::Invokevirtual(m_depth),
                        Instruction::Ireturn,
                    ],
                    cp.clone(),
                ),
                (
                    "callLoaderDepth",
                    "(Lcom/test/TestSM;)I",
                    vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(m_ld),
                        Instruction::Ireturn,
                    ],
                    cp.clone(),
                ),
                (
                    "callCurrentLoader",
                    "(Lcom/test/TestSM;)Ljava/lang/ClassLoader;",
                    vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(m_cl),
                        Instruction::Areturn,
                    ],
                    cp.clone(),
                ),
                (
                    "callCurrentClass",
                    "(Lcom/test/TestSM;)Ljava/lang/Class;",
                    vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(m_cur_cls),
                        Instruction::Areturn,
                    ],
                    cp.clone(),
                ),
                (
                    "callContext",
                    "(Lcom/test/TestSM;)[Ljava/lang/Class;",
                    vec![
                        Instruction::Aload_0,
                        Instruction::Invokevirtual(m_ctx),
                        Instruction::Areturn,
                    ],
                    cp,
                ),
            ],
            Some(loader),
        )?;
        loader.register(caller.clone()).await?;
        Ok(caller)
    }

    #[tokio::test]
    async fn test_security_manager_with_live_frames() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let boot = vm.class_loader().read().await.bootstrap().await?;
        let (_sm_cls, sm_obj) = build_test_sm(&thread, &boot).await?;

        let custom_loader = ristretto_classloader::ClassLoader::new(
            "user-loader",
            ristretto_classloader::ClassPath::from(&[] as &[&str]),
        );
        custom_loader.set_parent(Some(boot)).await;
        let cl_cls = thread.class("java/lang/ClassLoader").await?;
        let loader_obj = Value::from_object(
            vm.garbage_collector(),
            ristretto_classloader::Object::new(cl_cls)?,
        );
        custom_loader.set_object(Some(loader_obj)).await;
        let caller = build_caller_for_sm("com/test/UserCaller", &custom_loader).await?;

        let target = "com.test.UserCaller".to_object(&thread).await?;
        let m = caller
            .method("callDepth", "(Lcom/test/TestSM;Ljava/lang/String;)I")
            .expect("callDepth");
        assert_eq!(
            thread
                .execute(&caller, &m, &[sm_obj.clone(), target])
                .await?,
            Some(Value::Int(1))
        );

        let m = caller
            .method("callLoaderDepth", "(Lcom/test/TestSM;)I")
            .expect("callLoaderDepth");
        assert_eq!(
            thread
                .execute(&caller, &m, std::slice::from_ref(&sm_obj))
                .await?,
            Some(Value::Int(1))
        );

        let m = caller
            .method(
                "callCurrentLoader",
                "(Lcom/test/TestSM;)Ljava/lang/ClassLoader;",
            )
            .expect("cl");
        assert!(
            !thread
                .execute(&caller, &m, std::slice::from_ref(&sm_obj))
                .await?
                .expect("cl")
                .is_null()
        );

        let m = caller
            .method("callCurrentClass", "(Lcom/test/TestSM;)Ljava/lang/Class;")
            .expect("cc");
        assert!(
            !thread
                .execute(&caller, &m, std::slice::from_ref(&sm_obj))
                .await?
                .expect("cc")
                .is_null()
        );

        let m = caller
            .method("callContext", "(Lcom/test/TestSM;)[Ljava/lang/Class;")
            .expect("ctx");
        let ctx = thread.execute(&caller, &m, &[sm_obj]).await?.expect("ctx");
        assert_ne!(ctx.as_reference()?.as_class_vec_ref()?.1, [] as [Value; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn test_security_manager_reflection_and_privileged_boundaries() -> Result<()> {
        use ristretto_classfile::attributes::Instruction;

        let (vm, thread) = crate::test::java8_thread().await?;
        let boot = vm.class_loader().read().await.bootstrap().await?;
        let (_sm_cls, sm_obj) = build_test_sm(&thread, &boot).await?;

        let refl_cls = build_caller_for_sm("sun/reflect/TestBridge", &boot).await?;
        let m_ld = refl_cls
            .method("callLoaderDepth", "(Lcom/test/TestSM;)I")
            .expect("ld");
        assert_eq!(
            thread
                .execute(&refl_cls, &m_ld, std::slice::from_ref(&sm_obj))
                .await?,
            Some(Value::Int(-1))
        );
        let m_ctx_call = refl_cls
            .method("callContext", "(Lcom/test/TestSM;)[Ljava/lang/Class;")
            .expect("ctx");
        let ctx = thread
            .execute(&refl_cls, &m_ctx_call, std::slice::from_ref(&sm_obj))
            .await?
            .expect("ctx");
        assert_eq!(ctx.as_reference()?.as_class_vec_ref()?.1.len(), 1);
        let target = "java.lang.String".to_object(&thread).await?;
        let m_depth_call = refl_cls
            .method("callDepth", "(Lcom/test/TestSM;Ljava/lang/String;)I")
            .expect("d");
        assert_eq!(
            thread
                .execute(&refl_cls, &m_depth_call, &[sm_obj.clone(), target])
                .await?,
            Some(Value::Int(-1))
        );

        let mut cp = ristretto_classfile::ConstantPool::default();
        let tsm = cp.add_class("com/test/TestSM")?;
        let m_inner = cp.add_method_ref(tsm, "loaderDepth", "()I")?;
        let boot_caller = build_simple_class(
            "com/test/BootBridge",
            vec![(
                "callWithGuard",
                "(Lcom/test/TestSM;)I",
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(m_inner),
                    Instruction::Ireturn,
                ],
                cp.clone(),
            )],
            Some(&boot),
        )?;
        let priv_guard = ristretto_types::PrivilegedFrameGuard::enter(&*thread, None, None);
        let m_priv = boot_caller
            .method("callWithGuard", "(Lcom/test/TestSM;)I")
            .expect("priv");
        assert_eq!(
            thread
                .execute(&boot_caller, &m_priv, std::slice::from_ref(&sm_obj))
                .await?,
            Some(Value::Int(-1))
        );
        drop(priv_guard);

        let ac_cls = build_simple_class(
            "java/security/AccessController",
            vec![(
                "doPrivileged",
                "(Lcom/test/TestSM;)I",
                vec![
                    Instruction::Aload_0,
                    Instruction::Invokevirtual(m_inner),
                    Instruction::Ireturn,
                ],
                cp,
            )],
            Some(&boot),
        )?;
        let m_do_priv = ac_cls
            .method("doPrivileged", "(Lcom/test/TestSM;)I")
            .expect("ac");
        assert_eq!(
            thread.execute(&ac_cls, &m_do_priv, &[sm_obj]).await?,
            Some(Value::Int(-1))
        );
        Ok(())
    }
}
