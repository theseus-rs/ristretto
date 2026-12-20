//! End-to-end integration tests for runtime-registered custom intrinsics and VM resources.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::expect_used,
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions and expect/expect_err in Result-returning async tests"
)]

use ahash::AHashMap;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, JAVA_6, JAVA_21, Method, MethodAccessFlags,
};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_vm::Error::{ConfigurationError, InternalError, JavaError, Throwable};
use ristretto_vm::JavaError::{
    ExceptionInInitializerError, IllegalArgumentException, LinkageError, UnsatisfiedLinkError,
};
use ristretto_vm::{
    ClassPath, ConfigurationBuilder, CustomIntrinsic, IntrinsicMethod, JavaObject, Parameters,
    Result, Thread, VM,
};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// Helper to write a compiled `ClassFile` into a directory tree under `root`.
fn write_class(root: &Path, class_name: &str, class_file: &ClassFile<'_>) -> Result<()> {
    let mut bytes = Vec::new();
    class_file.to_bytes(&mut bytes)?;
    let path = root.join(format!("{class_name}.class"));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)?;
    Ok(())
}

/// Helper to create a `Code` attribute in `cp` with the given instructions.
fn code_attr(
    cp: &mut ConstantPool<'_>,
    max_stack: u16,
    max_locals: u16,
    code: Vec<Instruction>,
) -> Result<Attribute> {
    let name_index = cp.add_utf8("Code")?;
    Ok(Attribute::Code {
        name_index,
        max_stack,
        max_locals,
        code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    })
}

/// Helper to add a standard `public <init>()V` calling `super.<init>()V`.
fn add_default_ctor(cp: &mut ConstantPool<'_>, super_class: u16) -> Result<Method> {
    let init_name = cp.add_utf8("<init>")?;
    let init_desc = cp.add_utf8("()V")?;
    let super_init = cp.add_method_ref(super_class, "<init>", "()V")?;
    let attr = code_attr(
        cp,
        1,
        1,
        vec![
            Instruction::Aload_0,
            Instruction::Invokespecial(super_init),
            Instruction::Return,
        ],
    )?;
    Ok(Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: init_name,
        descriptor_index: init_desc,
        attributes: vec![attr],
    })
}

/// Helper to create a `public static native` method declaration.
fn static_native_method(
    cp: &mut ConstantPool<'_>,
    name: &str,
    descriptor: &str,
    synchronized: bool,
) -> Result<Method> {
    let name_index = cp.add_utf8(name)?;
    let descriptor_index = cp.add_utf8(descriptor)?;
    let mut access_flags =
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC | MethodAccessFlags::NATIVE;
    if synchronized {
        access_flags |= MethodAccessFlags::SYNCHRONIZED;
    }
    Ok(Method {
        access_flags,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    })
}

fn static_method(
    cp: &mut ConstantPool<'_>,
    name: &str,
    descriptor: &str,
    max_stack: u16,
    max_locals: u16,
    code: Vec<Instruction>,
) -> Result<Method> {
    Ok(Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: cp.add_utf8(name)?,
        descriptor_index: cp.add_utf8(descriptor)?,
        attributes: vec![code_attr(cp, max_stack, max_locals, code)?],
    })
}

/// Build `dev/example/Calc` with:
/// - `public static native int add(int, int)`
/// - `public static native String greetAsync(String)`
/// - `public static synchronized native int syncLocked(int)`
/// - `public static native void recordVoid(int)`
/// - `public static native int unimplementedNative()`
/// - `public static int sumLoop(int count)` -> calls `add(acc, i)` through `helper` in a hot loop
/// - `public static String callGreetAsync(String name)` -> delegates to `greetAsync(name)`
fn build_calc_class(root: &Path) -> Result<()> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("dev/example/Calc")?;
    let super_class = cp.add_class("java/lang/Object")?;

    let add_ref = cp.add_method_ref(this_class, "add", "(II)I")?;
    let helper_ref = cp.add_method_ref(this_class, "helper", "(II)I")?;
    let greet_desc_str = "(Ljava/lang/String;)Ljava/lang/String;";
    let greet_ref = cp.add_method_ref(this_class, "greetAsync", greet_desc_str)?;

    let ctor = add_default_ctor(&mut cp, super_class)?;
    let add_method = static_native_method(&mut cp, "add", "(II)I", false)?;
    let greet_method = static_native_method(&mut cp, "greetAsync", greet_desc_str, false)?;
    let sync_method = static_native_method(&mut cp, "syncLocked", "(I)I", true)?;
    let void_method = static_native_method(&mut cp, "recordVoid", "(I)V", false)?;
    let unimpl_method = static_native_method(&mut cp, "unimplementedNative", "()I", false)?;

    let helper = static_method(
        &mut cp,
        "helper",
        "(II)I",
        2,
        2,
        vec![
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Invokestatic(add_ref),
            Instruction::Ireturn,
        ],
    )?;
    let sum_loop = static_method(
        &mut cp,
        "sumLoop",
        "(I)I",
        4,
        3,
        vec![
            Instruction::Iconst_0,
            Instruction::Istore_1,
            Instruction::Iconst_1,
            Instruction::Istore_2,
            Instruction::Iload_2,
            Instruction::Iload_0,
            Instruction::If_icmpgt(15),
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::Invokestatic(helper_ref),
            Instruction::Istore_1,
            Instruction::Iinc(2, 1),
            Instruction::Goto(-14),
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
    )?;

    let call_greet = static_method(
        &mut cp,
        "callGreetAsync",
        greet_desc_str,
        2,
        1,
        vec![
            Instruction::Aload_0,
            Instruction::Invokestatic(greet_ref),
            Instruction::Areturn,
        ],
    )?;

    let class_file = ClassFile {
        version: JAVA_6,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![
            ctor,
            add_method,
            greet_method,
            sync_method,
            void_method,
            unimpl_method,
            helper,
            sum_loop,
            call_greet,
        ],
        ..Default::default()
    };
    write_class(root, "dev/example/Calc", &class_file)
}

async fn greet_async(thread: Arc<Thread>, mut params: Parameters) -> Result<Option<Value>> {
    tokio::task::yield_now().await;
    let name = params.pop()?.as_string()?;
    let greeting = format!("Hello, {name}!");
    let java_str = greeting.to_object(&thread).await?;
    Ok(Some(java_str))
}

async fn run_sync_and_async_scenario(interpreted: bool) -> Result<()> {
    let dir = TempDir::new()?;
    build_calc_class(dir.path())?;

    let void_recorded = Arc::new(AtomicI32::new(0));
    let void_recorded_closure = Arc::clone(&void_recorded);
    let call_count = Arc::new(AtomicUsize::new(0));
    let call_count_closure = Arc::clone(&call_count);

    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .interpreted(interpreted)
        .add_sync_intrinsic("dev/example/Calc.add(II)I", move |thread, mut params| {
            // The caller can be compiled or inlined. Check both public stack views.
            let frames = thread.frames()?;
            if thread.current_frame()?.method().name() != "helper"
                || !frames
                    .iter()
                    .map(|f| f.method().name())
                    .rev()
                    .take(2)
                    .eq(["helper", "sumLoop"])
            {
                return Err(InternalError("missing Java callback frames".to_owned()));
            }
            call_count_closure.fetch_add(1, Ordering::Relaxed);
            let b = params.pop_int()?;
            let a = params.pop_int()?;
            Ok(Some(Value::Int(a + b)))
        })
        .add_async_intrinsic(
            "dev/example/Calc.greetAsync(Ljava/lang/String;)Ljava/lang/String;",
            greet_async,
        )
        .add_sync_intrinsic("dev/example/Calc.syncLocked(I)I", |_thread, mut params| {
            let v = params.pop_int()?;
            if v < 0 {
                return Err(IllegalArgumentException("negative input".to_string()).into());
            }
            Ok(Some(Value::Int(v * 3)))
        })
        .add_sync_intrinsic(
            "dev/example/Calc.recordVoid(I)V",
            move |_thread, mut params| {
                let v = params.pop_int()?;
                void_recorded_closure.store(v, Ordering::SeqCst);
                Ok(None)
            },
        )
        .build()?;

    let vm = VM::new(config).await?;

    // Exercise sumLoop -> helper -> custom sync intrinsic through warmup and compiled calls.
    let mut last_sum = 0;
    for _ in 0..20 {
        let res = vm
            .try_invoke("dev/example/Calc", "sumLoop(I)I", &[Value::Int(100)])
            .await?;
        last_sum = res.as_i32()?;
    }
    assert_eq!(last_sum, 5050);
    assert_eq!(call_count.load(Ordering::Relaxed), 2000);

    // Async custom intrinsic with String argument/return value.
    let arg = vm.to_object(&"Ristretto").await?;
    let greeted = vm
        .try_invoke(
            "dev/example/Calc",
            "callGreetAsync(Ljava/lang/String;)Ljava/lang/String;",
            &[arg],
        )
        .await?;
    assert_eq!(greeted.as_string()?, "Hello, Ristretto!");

    // Void custom intrinsic with closure capture.
    assert_eq!(
        vm.invoke("dev/example/Calc", "recordVoid(I)V", &[Value::Int(99)])
            .await?,
        None
    );
    assert_eq!(void_recorded.load(Ordering::SeqCst), 99);

    // Synchronized native custom intrinsic (both Ok and Err paths release monitor cleanly).
    let ok_val = vm
        .try_invoke("dev/example/Calc", "syncLocked(I)I", &[Value::Int(14)])
        .await?;
    assert_eq!(ok_val.as_i32()?, 42);
    let err = vm
        .invoke("dev/example/Calc", "syncLocked(I)I", &[Value::Int(-1)])
        .await
        .expect_err("negative input should return IllegalArgumentException");
    assert!(matches!(err, JavaError(IllegalArgumentException(_))));
    // Calling again succeeds (monitor was released on error).
    let ok_again = vm
        .try_invoke("dev/example/Calc", "syncLocked(I)I", &[Value::Int(5)])
        .await?;
    assert_eq!(ok_again.as_i32()?, 15);

    // Unregistered native method still fails with UnsatisfiedLinkError.
    let unlink_err = vm
        .invoke(
            "dev/example/Calc",
            "unimplementedNative()I",
            &[] as &[Value],
        )
        .await
        .expect_err("unregistered native method should throw UnsatisfiedLinkError");
    assert!(matches!(unlink_err, JavaError(UnsatisfiedLinkError(_))));

    Ok(())
}

#[tokio::test]
async fn test_custom_intrinsics_interpreted() -> Result<()> {
    run_sync_and_async_scenario(true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_custom_intrinsics_jit() -> Result<()> {
    run_sync_and_async_scenario(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_custom_intrinsic_observes_synchronized_block() -> Result<()> {
    let dir = TempDir::new()?;
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("LockProbe")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let descriptor = "(Ljava/lang/Object;)Z";
    let probe = static_native_method(&mut cp, "probe", descriptor, false)?;
    let probe_ref = cp.add_method_ref(this_class, "probe", descriptor)?;
    let check = static_method(
        &mut cp,
        "check",
        descriptor,
        2,
        1,
        vec![
            Instruction::Aload_0,
            Instruction::Monitorenter,
            Instruction::Aload_0,
            Instruction::Invokestatic(probe_ref),
            Instruction::Aload_0,
            Instruction::Monitorexit,
            Instruction::Ireturn,
        ],
    )?;
    let class_file = ClassFile {
        version: JAVA_6,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![probe, check],
        ..Default::default()
    };
    write_class(dir.path(), "LockProbe", &class_file)?;

    for interpreted in [true, false] {
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[dir.path()]))
            .interpreted(interpreted)
            .add_sync_intrinsic(
                "LockProbe.probe(Ljava/lang/Object;)Z",
                move |thread, params| {
                    let vm = thread.vm()?;
                    let Some(IntrinsicMethod::Sync(holds_lock)) =
                        vm.method_registry()
                            .method("java/lang/Thread", "holdsLock", descriptor)
                    else {
                        return Err(InternalError("missing Thread.holdsLock".to_owned()));
                    };
                    holds_lock(thread, params)
                },
            )
            .build()?;
        let vm = VM::new(config).await?;
        for _ in 0..100 {
            // A previously inflated monitor would hide a missing thin-lock inflation.
            let lock = vm.object("java/lang/Object", "", &[] as &[Value]).await?;
            let held = vm
                .try_invoke("LockProbe", "check(Ljava/lang/Object;)Z", &[lock])
                .await?;
            assert!(held.as_bool()?, "interpreted={interpreted}");
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_custom_intrinsic_rejects_wrong_return_type() -> Result<()> {
    let dir = TempDir::new()?;
    build_calc_class(dir.path())?;
    for interpreted in [true, false] {
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[dir.path()]))
            .interpreted(interpreted)
            .add_sync_intrinsic("dev/example/Calc.add(II)I", |_, mut params| {
                let b = params.pop_int()?;
                let a = params.pop_int()?;
                if b > 100 {
                    return Ok(Some(Value::Long(42)));
                }
                Ok(Some(Value::Int(a + b)))
            })
            .add_sync_intrinsic("dev/example/Calc.syncLocked(I)I", |_, _| Ok(None))
            .add_sync_intrinsic("dev/example/Calc.recordVoid(I)V", |_, _| {
                Ok(Some(Value::Int(1)))
            })
            .add_async_intrinsic(
                "dev/example/Calc.greetAsync(Ljava/lang/String;)Ljava/lang/String;",
                |_, _| async { Ok(Some(Value::Int(1))) },
            )
            .build()?;
        let vm = VM::new(config).await?;
        for (method, arg) in [
            ("syncLocked(I)I", Value::Int(0)),
            ("recordVoid(I)V", Value::Int(0)),
            (
                "greetAsync(Ljava/lang/String;)Ljava/lang/String;",
                Value::null(),
            ),
        ] {
            let error = vm
                .invoke("dev/example/Calc", method, &[arg])
                .await
                .expect_err(method);
            assert!(matches!(error, InternalError(_)), "{method}: {error:?}");
        }

        // Switch to the wrong result only after the hot call site has been populated.
        for _ in 0..20 {
            let sum = vm
                .try_invoke("dev/example/Calc", "sumLoop(I)I", &[Value::Int(100)])
                .await?;
            assert_eq!(sum.as_i32()?, 5050);
        }
        let error = vm
            .invoke("dev/example/Calc", "sumLoop(I)I", &[Value::Int(101)])
            .await
            .expect_err("long returned for int");
        assert_return_type_error(error, "expected int, got long")?;
    }
    Ok(())
}

fn assert_return_type_error(error: ristretto_vm::Error, detail: &str) -> Result<()> {
    let Throwable(throwable) = error else {
        return Err(error);
    };
    let object = throwable.as_object_ref()?;
    assert_eq!(object.class().name(), "java/lang/InternalError");
    let message = object.value("detailMessage")?.as_string()?;
    assert!(message.contains(detail), "{message}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_jit_custom_sync_reference_return_checks_assignability() -> Result<()> {
    let dir = TempDir::new()?;
    build_calc_class(dir.path())?;
    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .interpreted(false)
        .add_sync_intrinsic(
            "dev/example/Calc.greetAsync(Ljava/lang/String;)Ljava/lang/String;",
            |thread, mut params| {
                let name = params.pop()?;
                if name.is_null() {
                    let bytes = Value::try_new_object(
                        thread.vm()?.garbage_collector(),
                        Reference::ByteArray(vec![1]),
                    )?;
                    return Ok(Some(bytes));
                }
                Ok(Some(name))
            },
        )
        .build()?;
    let vm = VM::new(config).await?;
    let caller = "callGreetAsync(Ljava/lang/String;)Ljava/lang/String;";
    let name = vm.to_object(&"text").await?;
    for _ in 0..100 {
        let result = vm
            .try_invoke("dev/example/Calc", caller, std::slice::from_ref(&name))
            .await?;
        assert_eq!(result.as_string()?, "text");
    }
    let error = vm
        .invoke("dev/example/Calc", caller, &[Value::null()])
        .await
        .expect_err("byte array returned for String");
    assert_return_type_error(error, "expected java/lang/String, got [B")
}

#[tokio::test]
async fn test_pre_registered_resource_manager_and_bulk_registration() -> Result<()> {
    #[derive(Debug, Default)]
    struct HardwareSim {
        motor_speed: Mutex<f64>,
    }

    let dir = TempDir::new()?;
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("dev/example/RobotHal")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let set_name = cp.add_utf8("setMotor")?;
    let set_desc = cp.add_utf8("(D)V")?;
    let get_name = cp.add_utf8("getMotor")?;
    let get_desc = cp.add_utf8("()D")?;
    let class_file = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC
                    | MethodAccessFlags::STATIC
                    | MethodAccessFlags::NATIVE,
                name_index: set_name,
                descriptor_index: set_desc,
                attributes: Vec::new(),
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC
                    | MethodAccessFlags::STATIC
                    | MethodAccessFlags::NATIVE,
                name_index: get_name,
                descriptor_index: get_desc,
                attributes: Vec::new(),
            },
        ],
        ..Default::default()
    };
    write_class(dir.path(), "dev/example/RobotHal", &class_file)?;

    let mut intrinsics = AHashMap::default();
    intrinsics.insert(
        "dev/example/RobotHal.setMotor(D)V",
        CustomIntrinsic::sync(|thread, mut params| {
            let speed = params.pop_double()?;
            let vm = thread.vm()?;
            let sim = vm
                .resource_manager()
                .get::<HardwareSim>()
                .expect("HardwareSim pre-registered");
            *sim.motor_speed.lock().expect("lock") = speed;
            Ok(None)
        }),
    );
    intrinsics.insert(
        "dev/example/RobotHal.getMotor()D",
        CustomIntrinsic::from_async(|thread, _params| async move {
            let vm = thread.vm()?;
            let sim = vm
                .resource_manager()
                .get::<HardwareSim>()
                .expect("HardwareSim pre-registered");
            let speed = *sim.motor_speed.lock().expect("lock");
            Ok(Some(Value::Double(speed)))
        }),
    );

    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .add_resource(HardwareSim::default())
        .add_intrinsics(intrinsics)
        .build()?;
    let vm = VM::new(config).await?;

    vm.invoke(
        "dev/example/RobotHal",
        "setMotor(D)V",
        &[Value::Double(0.75)],
    )
    .await?;
    let got = vm
        .try_invoke("dev/example/RobotHal", "getMotor()D", &[] as &[Value])
        .await?
        .as_f64()?;
    assert!((got - 0.75).abs() < f64::EPSILON);

    let host_sim = vm
        .resource_manager()
        .get::<HardwareSim>()
        .expect("host can read pre-registered resource");
    assert!((*host_sim.motor_speed.lock().expect("lock") - 0.75).abs() < f64::EPSILON);
    let original = Arc::downgrade(&host_sim);
    drop(host_sim);
    vm.resource_manager().insert(HardwareSim::default());
    assert!(original.upgrade().is_none());
    Ok(())
}

#[tokio::test]
async fn test_builtin_native_collision_errors_in_vm_new() -> Result<()> {
    let config = ConfigurationBuilder::new()
        .add_sync_intrinsic("java/lang/Object.hashCode()I", |_thread, _params| {
            Ok(Some(Value::Int(123)))
        })
        .build()?;
    let err = VM::new(config)
        .await
        .expect_err("reimplementing built-in native intrinsic must error");
    assert!(matches!(err, ConfigurationError(_)));
    assert!(err.to_string().contains("java/lang/Object.hashCode()I"));

    let config2 = ConfigurationBuilder::new()
        .add_sync_intrinsic(
            "java/lang/System.currentTimeMillis()J",
            |_thread, _params| Ok(Some(Value::Long(0))),
        )
        .build()?;
    let err2 = VM::new(config2)
        .await
        .expect_err("reimplementing System.currentTimeMillis must error");
    assert!(matches!(err2, ConfigurationError(_)));
    Ok(())
}

#[tokio::test]
async fn test_non_native_user_method_errors_with_linkage_error() -> Result<()> {
    let dir = TempDir::new()?;
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("dev/example/NonNative")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let compute_name = cp.add_utf8("compute")?;
    let compute_desc = cp.add_utf8("(I)I")?;
    let compute_code = code_attr(
        &mut cp,
        2,
        1,
        vec![
            Instruction::Iload_0,
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
    )?;
    let class_file = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: compute_name,
            descriptor_index: compute_desc,
            attributes: vec![compute_code],
        }],
        ..Default::default()
    };
    write_class(dir.path(), "dev/example/NonNative", &class_file)?;

    let called = Arc::new(AtomicUsize::new(0));
    let called_clone = Arc::clone(&called);
    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .add_sync_intrinsic(
            "dev/example/NonNative.compute(I)I",
            move |_thread, _params| {
                called_clone.fetch_add(1, Ordering::SeqCst);
                Ok(Some(Value::Int(999)))
            },
        )
        .build()?;
    let vm = VM::new(config).await?;
    let err = vm
        .class("dev/example/NonNative")
        .await
        .expect_err("loading class with non-native custom intrinsic conflict must error");
    assert!(
        matches!(err, JavaError(LinkageError(_))),
        "expected LinkageError, got {err:?}"
    );
    assert_eq!(called.load(Ordering::SeqCst), 0);

    // Also verify defense-in-depth when bypassing class linking via direct Class::from execution.
    let mut cp2 = ConstantPool::default();
    let this_class2 = cp2.add_class("dev/example/NonNative")?;
    let super_class2 = cp2.add_class("java/lang/Object")?;
    let compute_name2 = cp2.add_utf8("compute")?;
    let compute_desc2 = cp2.add_utf8("(I)I")?;
    let compute_code2 = code_attr(
        &mut cp2,
        2,
        1,
        vec![Instruction::Iload_0, Instruction::Ireturn],
    )?;
    let manual_class = Class::from(
        None,
        ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp2,
            this_class: this_class2,
            super_class: super_class2,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: compute_name2,
                descriptor_index: compute_desc2,
                attributes: vec![compute_code2],
            }],
            ..Default::default()
        },
    )?;
    let method = manual_class.try_get_method("compute", "(I)I")?;
    let thread = Thread::new(&Arc::downgrade(&vm), 1);
    let exec_err = thread
        .execute(&manual_class, &method, &[Value::Int(5)])
        .await
        .expect_err("direct execution of conflicting non-native method must error");
    assert!(
        matches!(exec_err, JavaError(LinkageError(_))),
        "expected LinkageError, got {exec_err:?}"
    );
    assert_eq!(called.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn test_non_native_jdk_method_errors_during_bootstrap() -> Result<()> {
    let config = ConfigurationBuilder::new()
        .add_sync_intrinsic("java/lang/String.length()I", |_thread, _params| {
            Ok(Some(Value::Int(42)))
        })
        .build()?;
    let err = VM::new(config)
        .await
        .expect_err("custom intrinsic targeting non-native JDK method must fail");
    assert!(
        matches!(
            &err,
            JavaError(LinkageError(msg) | ExceptionInInitializerError(msg))
                if msg.contains("java/lang/String.length()I")
        ),
        "expected LinkageError (or ExceptionInInitializerError wrapping it), got {err:?}"
    );
    Ok(())
}

#[tokio::test]
async fn test_abstract_interface_method_errors_with_linkage_error() -> Result<()> {
    let dir = TempDir::new()?;
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("dev/example/Api")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let run_name = cp.add_utf8("run")?;
    let run_desc = cp.add_utf8("()I")?;
    let class_file = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            name_index: run_name,
            descriptor_index: run_desc,
            attributes: Vec::new(),
        }],
        ..Default::default()
    };
    write_class(dir.path(), "dev/example/Api", &class_file)?;

    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .add_sync_intrinsic("dev/example/Api.run()I", |_, _| Ok(Some(Value::Int(1))))
        .build()?;
    let vm = VM::new(config).await?;
    let err = vm
        .class("dev/example/Api")
        .await
        .expect_err("abstract interface method must not bind to custom intrinsic");
    assert!(matches!(err, JavaError(LinkageError(_))));
    Ok(())
}

/// Emits `Sensor` interface, `BaseSensor` (native `read()`), `SubSensor` (non-native override
/// calling `super.read() + 10`), and `Driver` (`readVirtual` and `readInterface`).
fn build_sensor_hierarchy(root: &Path) -> Result<()> {
    // 1. Interface `dev/example/Sensor`: `int read()`
    {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("dev/example/Sensor")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let read_name = cp.add_utf8("read")?;
        let read_desc = cp.add_utf8("()I")?;
        let cf = ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::INTERFACE
                | ClassAccessFlags::ABSTRACT,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                name_index: read_name,
                descriptor_index: read_desc,
                attributes: Vec::new(),
            }],
            ..Default::default()
        };
        write_class(root, "dev/example/Sensor", &cf)?;
    }

    // 2. Base class `dev/example/BaseSensor implements Sensor`: `public native int read()`
    {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("dev/example/BaseSensor")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let sensor_iface = cp.add_class("dev/example/Sensor")?;
        let read_name = cp.add_utf8("read")?;
        let read_desc = cp.add_utf8("()I")?;
        let ctor = add_default_ctor(&mut cp, super_class)?;
        let cf = ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            interfaces: vec![sensor_iface],
            methods: vec![
                ctor,
                Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::NATIVE,
                    name_index: read_name,
                    descriptor_index: read_desc,
                    attributes: Vec::new(),
                },
            ],
            ..Default::default()
        };
        write_class(root, "dev/example/BaseSensor", &cf)?;
    }

    // 3. Subclass `dev/example/SubSensor extends BaseSensor`:
    //    `public int read() { return super.read() + 10; }`
    {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("dev/example/SubSensor")?;
        let super_class = cp.add_class("dev/example/BaseSensor")?;
        let read_name = cp.add_utf8("read")?;
        let read_desc = cp.add_utf8("()I")?;
        let super_read = cp.add_method_ref(super_class, "read", "()I")?;
        let ctor = add_default_ctor(&mut cp, super_class)?;
        let read_code = code_attr(
            &mut cp,
            3,
            1,
            vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(super_read),
                Instruction::Bipush(10),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        )?;
        let cf = ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class,
            super_class,
            methods: vec![
                ctor,
                Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index: read_name,
                    descriptor_index: read_desc,
                    attributes: vec![read_code],
                },
            ],
            ..Default::default()
        };
        write_class(root, "dev/example/SubSensor", &cf)?;
    }

    build_sensor_driver(root)
}

fn build_sensor_driver(root: &Path) -> Result<()> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("dev/example/Driver")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let base_class = cp.add_class("dev/example/BaseSensor")?;
    let iface_class = cp.add_class("dev/example/Sensor")?;
    let base_read = cp.add_method_ref(base_class, "read", "()I")?;
    let iface_read = cp.add_interface_method_ref(iface_class, "read", "()I")?;

    let virtual_name = cp.add_utf8("readVirtual")?;
    let virtual_desc = cp.add_utf8("(Ldev/example/BaseSensor;)I")?;
    let virtual_code = code_attr(
        &mut cp,
        2,
        1,
        vec![
            Instruction::Aload_0,
            Instruction::Invokevirtual(base_read),
            Instruction::Ireturn,
        ],
    )?;

    let interface_name = cp.add_utf8("readInterface")?;
    let interface_desc = cp.add_utf8("(Ldev/example/Sensor;)I")?;
    let interface_code = code_attr(
        &mut cp,
        2,
        1,
        vec![
            Instruction::Aload_0,
            Instruction::Invokeinterface(iface_read, 1),
            Instruction::Ireturn,
        ],
    )?;

    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: virtual_name,
                descriptor_index: virtual_desc,
                attributes: vec![virtual_code],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: interface_name,
                descriptor_index: interface_desc,
                attributes: vec![interface_code],
            },
        ],
        ..Default::default()
    };
    write_class(root, "dev/example/Driver", &cf)
}

#[tokio::test]
async fn test_virtual_special_and_interface_dispatch_with_custom_intrinsics() -> Result<()> {
    let dir = TempDir::new()?;
    build_sensor_hierarchy(dir.path())?;

    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .add_sync_intrinsic("dev/example/BaseSensor.read()I", |_thread, mut params| {
            // Verify `this` receiver was passed for the instance native method.
            let receiver = params.pop_reference()?;
            assert!(receiver.is_some());
            Ok(Some(Value::Int(32)))
        })
        .build()?;
    let vm = VM::new(config).await?;

    let base_obj = vm
        .object("dev/example/BaseSensor", "", &[] as &[Value])
        .await?;
    let sub_obj = vm
        .object("dev/example/SubSensor", "", &[] as &[Value])
        .await?;

    // invokevirtual on BaseSensor -> custom intrinsic (32)
    assert_eq!(
        vm.try_invoke(
            "dev/example/Driver",
            "readVirtual(Ldev/example/BaseSensor;)I",
            std::slice::from_ref(&base_obj),
        )
        .await?
        .as_i32()?,
        32
    );
    // invokevirtual on SubSensor -> Java bytecode override calling invokespecial BaseSensor.read() + 10 = 42
    assert_eq!(
        vm.try_invoke(
            "dev/example/Driver",
            "readVirtual(Ldev/example/BaseSensor;)I",
            std::slice::from_ref(&sub_obj),
        )
        .await?
        .as_i32()?,
        42
    );
    // invokeinterface on BaseSensor -> custom intrinsic (32)
    assert_eq!(
        vm.try_invoke(
            "dev/example/Driver",
            "readInterface(Ldev/example/Sensor;)I",
            std::slice::from_ref(&base_obj),
        )
        .await?
        .as_i32()?,
        32
    );
    // invokeinterface on SubSensor -> Java bytecode override -> 42
    assert_eq!(
        vm.try_invoke(
            "dev/example/Driver",
            "readInterface(Ldev/example/Sensor;)I",
            std::slice::from_ref(&sub_obj),
        )
        .await?
        .as_i32()?,
        42
    );
    Ok(())
}

#[tokio::test]
async fn test_isolated_per_vm_custom_intrinsic_state() -> Result<()> {
    let dir = TempDir::new()?;
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("dev/example/Counter")?;
    let super_class = cp.add_class("java/lang/Object")?;
    let next_name = cp.add_utf8("next")?;
    let next_desc = cp.add_utf8("()I")?;
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: cp,
        this_class,
        super_class,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC
                | MethodAccessFlags::STATIC
                | MethodAccessFlags::NATIVE,
            name_index: next_name,
            descriptor_index: next_desc,
            attributes: Vec::new(),
        }],
        ..Default::default()
    };
    write_class(dir.path(), "dev/example/Counter", &cf)?;

    let counter_a = Arc::new(AtomicI32::new(100));
    let counter_b = Arc::new(AtomicI32::new(500));

    let vm_a = VM::new(
        ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[dir.path()]))
            .add_sync_intrinsic("dev/example/Counter.next()I", move |_, _| {
                Ok(Some(Value::Int(counter_a.fetch_add(1, Ordering::SeqCst))))
            })
            .build()?,
    )
    .await?;

    let vm_b = VM::new(
        ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[dir.path()]))
            .add_sync_intrinsic("dev/example/Counter.next()I", move |_, _| {
                Ok(Some(Value::Int(counter_b.fetch_add(10, Ordering::SeqCst))))
            })
            .build()?,
    )
    .await?;

    assert_eq!(
        vm_a.try_invoke("dev/example/Counter", "next()I", &[] as &[Value])
            .await?
            .as_i32()?,
        100
    );
    assert_eq!(
        vm_b.try_invoke("dev/example/Counter", "next()I", &[] as &[Value])
            .await?
            .as_i32()?,
        500
    );
    assert_eq!(
        vm_a.try_invoke("dev/example/Counter", "next()I", &[] as &[Value])
            .await?
            .as_i32()?,
        101
    );
    assert_eq!(
        vm_b.try_invoke("dev/example/Counter", "next()I", &[] as &[Value])
            .await?
            .as_i32()?,
        510
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_custom_sync_intrinsic_error_from_jit_trampoline() -> Result<()> {
    let dir = TempDir::new()?;
    build_calc_class(dir.path())?;

    let config = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[dir.path()]))
        .interpreted(false)
        .add_sync_intrinsic("dev/example/Calc.add(II)I", |_thread, mut params| {
            let b = params.pop_int()?;
            let a = params.pop_int()?;
            if a + b > 20_000 {
                return Err(IllegalArgumentException("sum limit exceeded".to_string()).into());
            }
            Ok(Some(Value::Int(a + b)))
        })
        .build()?;
    let vm = VM::new(config).await?;

    // Warm up `sumLoop` so Fast-JIT compiles it and binds the `CustomSync` trampoline.
    for _ in 0..25 {
        let sum = vm
            .try_invoke("dev/example/Calc", "sumLoop(I)I", &[Value::Int(100)])
            .await?
            .as_i32()?;
        assert_eq!(sum, 5050);
    }

    // Trigger error from inside the JIT-compiled trampoline call.
    let err = vm
        .invoke("dev/example/Calc", "sumLoop(I)I", &[Value::Int(300)])
        .await
        .expect_err("exceeding sum limit should throw IllegalArgumentException");
    match err {
        Throwable(throwable) => {
            let object = throwable.as_object_ref()?;
            assert_eq!(object.class().name(), "java/lang/IllegalArgumentException");
            let message = object.value("detailMessage")?.as_string()?;
            assert_eq!(message, "sum limit exceeded");
        }
        other => panic!("expected Throwable(IllegalArgumentException), got {other:?}"),
    }
    Ok(())
}
