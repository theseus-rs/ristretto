use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Frame, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/misc/VM.getNanoTimeAdjustment(J)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_nano_time_adjustment<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let offset_secs = parameters.pop_long()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
    let now_secs = i64::try_from(now.as_secs())
        .map_err(|e| ristretto_types::Error::InternalError(e.to_string()))?;
    let nanos_of_sec = i64::from(now.subsec_nanos());
    // Return nanoseconds adjustment: (now_secs - offset_secs) * 1_000_000_000 + nanos_of_sec
    let diff_secs = now_secs.saturating_sub(offset_secs);
    let result = diff_secs
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos_of_sec);
    Ok(Some(Value::Long(result)))
}

#[intrinsic_method(
    "jdk/internal/misc/VM.getRuntimeArguments()[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_runtime_arguments<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let args = vm.runtime_arguments();
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        values.push(arg.as_str().to_object(&thread).await?);
    }
    let string_array_class = thread.class("[Ljava/lang/String;").await?;
    let reference = Reference::try_from((string_array_class, values))?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method("jdk/internal/misc/VM.getegid()J", GreaterThanOrEqual(JAVA_11))]
pub fn getegid<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX getegid syscall")]
        // SAFETY: `libc::getegid` is an infallible POSIX syscall with no pointer arguments.
        let egid = unsafe { libc::getegid() };
        Ok(Some(Value::Long(i64::from(egid))))
    }
    #[cfg(not(unix))]
    {
        Ok(Some(Value::Long(-1)))
    }
}

#[intrinsic_method("jdk/internal/misc/VM.geteuid()J", GreaterThanOrEqual(JAVA_11))]
pub fn geteuid<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX geteuid syscall")]
        // SAFETY: `libc::geteuid` is an infallible POSIX syscall with no pointer arguments.
        let euid = unsafe { libc::geteuid() };
        Ok(Some(Value::Long(i64::from(euid))))
    }
    #[cfg(not(unix))]
    {
        Ok(Some(Value::Long(-1)))
    }
}

#[intrinsic_method("jdk/internal/misc/VM.getgid()J", GreaterThanOrEqual(JAVA_11))]
pub fn getgid<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX getgid syscall")]
        // SAFETY: `libc::getgid` is an infallible POSIX syscall with no pointer arguments.
        let gid = unsafe { libc::getgid() };
        Ok(Some(Value::Long(i64::from(gid))))
    }
    #[cfg(not(unix))]
    {
        Ok(Some(Value::Long(-1)))
    }
}

#[intrinsic_method("jdk/internal/misc/VM.getuid()J", GreaterThanOrEqual(JAVA_11))]
pub fn getuid<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX getuid syscall")]
        // SAFETY: `libc::getuid` is an infallible POSIX syscall with no pointer arguments.
        let uid = unsafe { libc::getuid() };
        Ok(Some(Value::Long(i64::from(uid))))
    }
    #[cfg(not(unix))]
    {
        Ok(Some(Value::Long(-1)))
    }
}

#[intrinsic_method("jdk/internal/misc/VM.initialize()V", GreaterThanOrEqual(JAVA_11))]
pub fn initialize<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/VM.initializeFromArchive(Ljava/lang/Class;)V",
    Equal(JAVA_11)
)]
pub fn initialize_from_archive<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let class = parameters.pop_reference().ok().flatten();
    let vm = thread.vm()?;
    let state = crate::jdk::internal::misc::cds::CdsState::for_vm(&*vm)?;
    state.initialize_class_from_archive(class.as_ref());
    Ok(None)
}

fn is_platform_or_ext_loader(loader: &Value) -> bool {
    loader.as_object_ref().is_ok_and(|obj| {
        matches!(
            obj.class().name(),
            "jdk/internal/loader/ClassLoaders$PlatformClassLoader"
                | "sun/misc/Launcher$ExtClassLoader"
        )
    })
}

fn is_generated_reflection_accessor(class_name: &str) -> bool {
    class_name.starts_with("sun/reflect/GeneratedMethodAccessor")
        || class_name.starts_with("sun/reflect/GeneratedConstructorAccessor")
        || class_name.starts_with("sun/reflect/GeneratedSerializationConstructorAccessor")
        || class_name.starts_with("jdk/internal/reflect/GeneratedMethodAccessor")
        || class_name.starts_with("jdk/internal/reflect/GeneratedConstructorAccessor")
        || class_name.starts_with("jdk/internal/reflect/GeneratedSerializationConstructorAccessor")
}

#[intrinsic_method(
    "jdk/internal/misc/VM.latestUserDefinedLoader0()Ljava/lang/ClassLoader;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn latest_user_defined_loader_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = thread.frames().await?;
    for frame in frames.iter().rev() {
        let class = frame.class();
        if is_generated_reflection_accessor(class.name()) {
            continue;
        }
        let class_loader = if let Some(class_mirror) = class.object()? {
            class_mirror.as_object_ref()?.value("classLoader")?
        } else if let Some(loader) = class.class_loader()? {
            if loader.name() == "bootstrap" {
                Value::Object(None)
            } else if let Some(loader_obj) = loader.object().await {
                loader_obj
            } else {
                let class_mirror = class.to_object(&thread).await?;
                class_mirror.as_object_ref()?.value("classLoader")?
            }
        } else {
            Value::Object(None)
        };
        if class_loader.is_null() || is_platform_or_ext_loader(&class_loader) {
            continue;
        }
        return Ok(Some(class_loader));
    }
    Ok(Some(Value::Object(None)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_nano_time_adjustment() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let params = Parameters::new(vec![Value::Long(0)]);
        let result = get_nano_time_adjustment(thread, params);
        assert!(result.is_ok());
        let value = result.unwrap();
        assert!(matches!(value, Some(Value::Long(_))));
    }

    #[tokio::test]
    async fn test_get_runtime_arguments() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = get_runtime_arguments(thread, Parameters::default())
            .await?
            .expect("arguments");
        let args: Vec<Value> = value.try_into()?;
        assert_eq!(args, Vec::<Value>::new());
        Ok(())
    }

    #[tokio::test]
    async fn test_getegid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = getegid(thread, Parameters::default())?
            .expect("egid")
            .as_i64()?;
        #[cfg(unix)]
        assert!(value >= 0);
        #[cfg(not(unix))]
        assert_eq!(value, -1);
        Ok(())
    }

    #[tokio::test]
    async fn test_geteuid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = geteuid(thread, Parameters::default())?
            .expect("euid")
            .as_i64()?;
        #[cfg(unix)]
        assert!(value >= 0);
        #[cfg(not(unix))]
        assert_eq!(value, -1);
        Ok(())
    }

    #[tokio::test]
    async fn test_getgid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = getgid(thread, Parameters::default())?
            .expect("gid")
            .as_i64()?;
        #[cfg(unix)]
        assert!(value >= 0);
        #[cfg(not(unix))]
        assert_eq!(value, -1);
        Ok(())
    }

    #[tokio::test]
    async fn test_getuid() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = getuid(thread, Parameters::default())?
            .expect("uid")
            .as_i64()?;
        #[cfg(unix)]
        assert!(value >= 0);
        #[cfg(not(unix))]
        assert_eq!(value, -1);
        Ok(())
    }

    #[tokio::test]
    async fn test_initialize() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = initialize(thread, Parameters::default())?;
        assert_eq!(value, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_initialize_from_archive() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let value = initialize_from_archive(thread, Parameters::default())?;
        assert_eq!(value, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_latest_user_defined_loader_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = latest_user_defined_loader_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[test]
    fn test_is_generated_reflection_accessor() {
        for name in [
            "sun/reflect/GeneratedMethodAccessor1",
            "sun/reflect/GeneratedConstructorAccessor2",
            "sun/reflect/GeneratedSerializationConstructorAccessor3",
            "jdk/internal/reflect/GeneratedMethodAccessor4",
            "jdk/internal/reflect/GeneratedConstructorAccessor5",
            "jdk/internal/reflect/GeneratedSerializationConstructorAccessor6",
        ] {
            assert!(is_generated_reflection_accessor(name));
        }
        assert!(!is_generated_reflection_accessor("java/lang/Object"));
    }

    #[tokio::test]
    async fn test_is_platform_or_ext_loader_and_runtime_arguments() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(!is_platform_or_ext_loader(&Value::Object(None)));
        let obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        assert!(!is_platform_or_ext_loader(&obj));

        let platform_loader = thread
            .try_invoke(
                "java.lang.ClassLoader",
                "getPlatformClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
        assert!(is_platform_or_ext_loader(&platform_loader));

        // Verify get_runtime_arguments with configured arguments
        let config = ristretto_vm::ConfigurationBuilder::new()
            .runtime_arguments(vec!["-Xmx256m".to_string(), "-Dfoo=bar".to_string()])
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        let t = ristretto_vm::Thread::new(&Arc::downgrade(&vm), 1);
        let args_val = get_runtime_arguments(t, Parameters::default())
            .await?
            .expect("args");
        let args: Vec<Value> = args_val.try_into()?;
        assert_eq!(args.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn test_latest_user_defined_loader_0_from_bytecode_frame() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{ClassFile, ConstantPool, JAVA_21, Method, MethodAccessFlags};
        use ristretto_classloader::{Class, ClassLoader};

        let (vm, thread) = crate::test::thread().await?;
        // Build a tiny class whose static method calls jdk/internal/misc/VM.latestUserDefinedLoader0()
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("TestUserLoaderCaller")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let m_name = cp.add_utf8("call")?;
        let m_desc = cp.add_utf8("()Ljava/lang/ClassLoader;")?;
        let code_attr_name = cp.add_utf8("Code")?;
        let vm_cls = cp.add_class("jdk/internal/misc/VM")?;
        let vm_method_ref = cp.add_method_ref(
            vm_cls,
            "latestUserDefinedLoader",
            "()Ljava/lang/ClassLoader;",
        )?;
        let cf = ClassFile {
            version: JAVA_21,
            constant_pool: cp,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: m_name,
                descriptor_index: m_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_attr_name,
                    max_stack: 2,
                    max_locals: 0,
                    code: vec![
                        Instruction::Invokestatic(vm_method_ref),
                        Instruction::Areturn,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        };

        // 1. Register under a custom non-bootstrap ClassLoader with an associated loader object
        let app_loader = thread
            .try_invoke(
                "java.lang.ClassLoader",
                "getSystemClassLoader()Ljava/lang/ClassLoader;",
                &[] as &[Value],
            )
            .await?;
        let custom_loader = ClassLoader::new("custom-user-loader", vm.class_path().clone());
        custom_loader.set_object(Some(app_loader.clone())).await;
        let class = Class::from(Some(Arc::downgrade(&custom_loader)), cf.clone())?;
        class.set_module_name(Some("java.base".to_string()))?;
        custom_loader.register(class.clone()).await?;
        let method = class
            .method("call", "()Ljava/lang/ClassLoader;")
            .expect("method");
        let result = thread
            .execute(&class, &method, &[] as &[Value])
            .await?
            .expect("loader");
        assert!(!result.is_null());

        // 2. Also execute with a bootstrap-loaded class (no mirror yet) to exercise bootstrap skip
        let boot_loader = vm.class_loader().read().await.bootstrap().await?;
        let mut cf2 = cf;
        let mut cp2 = cf2.constant_pool;
        let this_cls2 = cp2.add_class("TestBootLoaderCaller")?;
        cf2.constant_pool = cp2;
        cf2.this_class = this_cls2;
        let boot_class = Class::from(Some(Arc::downgrade(&boot_loader)), cf2)?;
        boot_class.set_module_name(Some("java.base".to_string()))?;
        boot_loader.register(boot_class.clone()).await?;
        let method2 = boot_class
            .method("call", "()Ljava/lang/ClassLoader;")
            .expect("method2");
        let result2 = thread
            .execute(&boot_class, &method2, &[] as &[Value])
            .await?
            .expect("boot result");
        assert!(is_platform_or_ext_loader(&result2));
        Ok(())
    }
}
