//! Execute the shared monitor ownership/cancellation contract on native and WASI.
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, JAVA_5, Method, MethodAccessFlags,
};
use ristretto_classloader::{
    ClassPath, ClassPathEntry, GcObject, GcObjectWeak, Memory, Reference, Value,
};
use ristretto_gc::{GarbageCollector, ReferenceKind};
use ristretto_vm::{ConfigurationBuilder, Result, Thread, VM};
use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

async fn class_path() -> Result<ClassPath> {
    let mut pool = ConstantPool::new();
    let this_class = pool.add_class("PortableMonitor")?;
    let super_class = pool.add_class("java/lang/Object")?;
    let code_name = pool.add_utf8("Code")?;
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: pool.add_utf8("spin")?,
        descriptor_index: pool.add_utf8("([I)V")?,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Aload_0,
                Instruction::Monitorenter,
                Instruction::Aload_0,
                Instruction::Monitorenter,
                Instruction::Aload_0,
                Instruction::Iconst_0,
                Instruction::Iaload,
                Instruction::Ifeq(-3),
                Instruction::Aload_0,
                Instruction::Monitorexit,
                Instruction::Aload_0,
                Instruction::Monitorexit,
                Instruction::Return,
                Instruction::Astore_1,
                Instruction::Aload_0,
                Instruction::Monitorexit,
                Instruction::Aload_0,
                Instruction::Monitorexit,
                Instruction::Aload_1,
                Instruction::Athrow,
            ],
            exception_table: vec![ExceptionTableEntry {
                range_pc: 4..10,
                handler_pc: 15,
                catch_type: 0,
            }],
            attributes: vec![],
        }],
    };
    let file = ClassFile {
        version: JAVA_5,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        constant_pool: pool,
        this_class,
        super_class,
        methods: vec![method],
        ..Default::default()
    };
    let mut bytes = Vec::new();
    file.to_bytes(&mut bytes)?;
    let memory = Memory::new("portable-monitors");
    memory.add_class(&bytes).await?;
    Ok(ClassPath::new(vec![ClassPathEntry::Memory(memory)]))
}

fn owner(value: &Value) -> Result<&GcObject> {
    match value {
        Value::Object(Some(owner)) => Ok(owner),
        _ => Err(ristretto_vm::Error::InternalError(
            "missing monitor object".to_owned(),
        )),
    }
}

fn monitor(vm: &VM, value: &Value) -> Result<Arc<ristretto_types::monitor::Monitor>> {
    let id = ristretto_intrinsics::get_monitor_id(owner(value)?)
        .ok_or_else(|| ristretto_vm::Error::InternalError("missing monitor identity".to_owned()))?;
    Ok(ristretto_types::VM::monitor_registry(vm).monitor(id))
}

#[expect(
    clippy::panic_in_result_fn,
    reason = "integration assertions report invariant failures while setup errors propagate"
)]
#[tokio::test]
async fn monitor_wait_cancel_release_and_reclaim() -> Result<()> {
    let gc = GarbageCollector::with_config(
        ristretto_gc::Configuration::builder()
            .threads(0)
            .max_heap_bytes(32 * 1024 * 1024)
            .build(),
    );
    let mut config = ConfigurationBuilder::new()
        .garbage_collector(gc.clone())
        .interpreted(true)
        .class_path(class_path().await?);
    if let Ok(home) = std::env::var("RISTRETTO_GC_JAVA_HOME") {
        config = config.java_home(home.into());
    }
    let vm = VM::new(config.build()?).await?;
    gc.stop()?;
    assert_eq!(gc.registered_workers(), 0);
    let thread = Thread::new(&Arc::downgrade(&vm), 333);
    let class = vm.class("PortableMonitor").await?;
    let method = class.try_get_method("spin", "([I)V")?;
    let array = Value::try_new_object_async(&gc, Reference::IntArray(vec![0])).await?;
    let lock = monitor(&vm, &array)?;
    let weak = GcObjectWeak::new(owner(&array)?, ReferenceKind::Weak);
    let parameters = [array];
    let mut execution = Box::pin(thread.execute(&class, &method, &parameters));
    assert!(
        execution
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(
        lock.is_owned_by(thread.id()),
        "the bytecode must acquire its monitor"
    );
    let mut contender = Box::pin(lock.acquire(999));
    assert!(
        contender
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let garbage = Value::try_new_object_async(&gc, Reference::IntArray(vec![7])).await?;
    let garbage_weak = GcObjectWeak::new(owner(&garbage)?, ReferenceKind::Weak);
    drop(garbage);
    gc.collect_full()?;
    gc.collect_full()?;
    assert!(weak.upgrade().is_some());
    assert!(garbage_weak.upgrade().is_none());
    drop(execution);
    assert!(thread.frames()?.is_empty());
    assert!(!lock.is_owned_by(thread.id()));
    assert!(matches!(
        contender
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Ready(Ok(()))
    ));
    assert!(
        lock.release(999)?,
        "both recursive entries must be released"
    );
    drop(contender);
    drop(parameters);
    gc.collect_full()?;
    gc.collect_full()?;
    assert!(weak.upgrade().is_none());

    let array = Value::try_new_object_async(&gc, Reference::IntArray(vec![1])).await?;
    let lock = monitor(&vm, &array)?;
    lock.acquire(999).await?;
    let parameters = [array];
    let mut waiting = Box::pin(thread.execute(&class, &method, &parameters));
    assert!(
        waiting
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    drop(waiting);
    assert!(lock.is_owned_by(999));
    assert!(lock.release(999)?);
    assert_eq!(thread.execute(&class, &method, &parameters).await?, None);
    assert!(!lock.is_owned_by(thread.id()));
    assert!(thread.frames()?.is_empty());

    let empty = Value::try_new_object_async(&gc, Reference::IntArray(vec![])).await?;
    let lock = monitor(&vm, &empty)?;
    let result = thread.execute(&class, &method, &[empty]).await;
    assert!(
        matches!(result, Err(ristretto_vm::Error::Throwable(_))),
        "{result:?}"
    );
    assert!(!lock.is_owned_by(thread.id()));
    lock.acquire(999).await?;
    assert!(lock.release(999)?);
    println!("portable monitor cancellation/reclamation passed");
    Ok(())
}

#[tokio::test]
#[expect(clippy::panic_in_result_fn, reason = "integration test assertions")]
async fn monitor_registry_reclaims_monitors_after_gc() -> Result<()> {
    const EPHEMERAL_IMMIX: usize = 150;
    const EPHEMERAL_LOS: usize = 10;

    let config = ConfigurationBuilder::new().interpreted(true).build()?;
    let vm = VM::new(config).await?;
    let gc = vm.garbage_collector().clone();
    let thread = Thread::new(&Arc::downgrade(&vm), 3);

    // Keep one synchronized object rooted across GC to verify live monitors survive.
    let live_obj = Value::try_new_object_async(&gc, Reference::IntArray(vec![7])).await?;
    let Value::Object(Some(reference)) = &live_obj else {
        return Err(ristretto_vm::Error::InternalError(
            "expected object reference".to_string(),
        ));
    };
    let live_id = reference.as_handle_i64();
    let live_monitor = ristretto_types::VM::monitor_registry(&*vm).monitor(live_id);
    live_monitor.acquire(thread.id()).await?;
    assert!(live_monitor.release(thread.id())?);
    drop(live_monitor);

    let registry = ristretto_types::VM::monitor_registry(&*vm);
    gc.collect_full_async().await?;
    let baseline = registry.len();
    assert!(baseline >= 1);
    assert!(registry.contains(live_id));

    // Synchronize on 150 short-lived Immix objects and 10 short-lived LOS arrays (>16 KiB).
    let mut short_lived_ids = Vec::with_capacity(EPHEMERAL_IMMIX + EPHEMERAL_LOS);
    {
        let mut short_lived = Vec::with_capacity(EPHEMERAL_IMMIX + EPHEMERAL_LOS);
        for i in 0..EPHEMERAL_IMMIX {
            let obj =
                Value::try_new_object_async(&gc, Reference::IntArray(vec![i32::try_from(i)?]))
                    .await?;
            let Value::Object(Some(obj_ref)) = &obj else {
                return Err(ristretto_vm::Error::InternalError(
                    "expected object reference".to_string(),
                ));
            };
            short_lived_ids.push(obj_ref.as_handle_i64());
            let lock = monitor(&vm, &obj)?;
            lock.acquire(thread.id()).await?;
            assert!(lock.release(thread.id())?);
            short_lived.push(obj);
        }
        for _ in 0..EPHEMERAL_LOS {
            let los = Value::try_new_object_async(&gc, Reference::ByteArray(vec![0i8; 32 * 1024]))
                .await?;
            let Value::Object(Some(los_ref)) = &los else {
                return Err(ristretto_vm::Error::InternalError(
                    "expected object reference".to_string(),
                ));
            };
            short_lived_ids.push(los_ref.as_handle_i64());
            let lock = monitor(&vm, &los)?;
            lock.acquire(thread.id()).await?;
            assert!(lock.release(thread.id())?);
            short_lived.push(los);
        }
        assert_eq!(short_lived.len(), EPHEMERAL_IMMIX + EPHEMERAL_LOS);
        let peak = registry.len();
        assert!(
            peak >= baseline + EPHEMERAL_IMMIX + EPHEMERAL_LOS,
            "expected monitor registry to grow from {baseline} to at least {}, got {peak}",
            baseline + EPHEMERAL_IMMIX + EPHEMERAL_LOS
        );
        for &id in &short_lived_ids {
            assert!(registry.contains(id));
        }
    }

    // Trigger full GC passes so all short-lived objects are swept and their monitors removed.
    gc.collect_full_async().await?;
    gc.collect_full_async().await?;

    assert!(
        registry.contains(live_id),
        "live object monitor was unexpectedly reclaimed by GC"
    );
    let leaked = short_lived_ids
        .iter()
        .filter(|&&id| registry.contains(id))
        .count();
    assert_eq!(
        leaked, 0,
        "MonitorRegistry leaked {leaked} short-lived monitor(s) after GC"
    );
    drop(live_obj);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
const VT_WAIT_INTERRUPT_SOURCE: &str = r#"
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicReference;

public class VtWaitInterruptTest {
    private static void waitInsideHelper(Object lock, CountDownLatch entering) throws InterruptedException {
        synchronized (lock) {
            entering.countDown();
            lock.wait();
        }
    }

    public static String run() throws Exception {
        // 1. Caught InterruptedException + stack trace verification
        Object lock1 = new Object();
        CountDownLatch entering1 = new CountDownLatch(1);
        AtomicReference<Throwable> caughtRef = new AtomicReference<>();
        Thread vt1 = Thread.ofVirtual().start(() -> {
            try {
                waitInsideHelper(lock1, entering1);
            } catch (InterruptedException e) {
                if (Thread.currentThread().isInterrupted()) {
                    caughtRef.set(new AssertionError("interrupt status was not cleared"));
                    return;
                }
                caughtRef.set(e);
            }
        });
        entering1.await();
        Thread.sleep(30);
        vt1.interrupt();
        vt1.join(5000);
        Throwable caught = caughtRef.get();
        if (!(caught instanceof InterruptedException)) {
            throw new AssertionError("expected InterruptedException, got: " + caught);
        }
        StackTraceElement[] trace = caught.getStackTrace();
        boolean sawWait = false;
        boolean sawHelper = false;
        for (StackTraceElement el : trace) {
            if ("java.lang.Object".equals(el.getClassName()) && el.getMethodName().startsWith("wait")) {
                sawWait = true;
            }
            if ("VtWaitInterruptTest".equals(el.getClassName()) && "waitInsideHelper".equals(el.getMethodName())) {
                if (el.getLineNumber() <= 0) {
                    throw new AssertionError("invalid line number on caller frame: " + el);
                }
                sawHelper = true;
            }
        }
        if (!sawWait || !sawHelper) {
            throw new AssertionError("unexpected stack trace: sawWait=" + sawWait + ", sawHelper=" + sawHelper);
        }

        // 2. Uncaught exception triggered from interrupted wait reaches UncaughtExceptionHandler
        Object lock2 = new Object();
        CountDownLatch entering2 = new CountDownLatch(1);
        AtomicReference<Throwable> uncaughtRef = new AtomicReference<>();
        Thread vt2 = Thread.ofVirtual()
            .uncaughtExceptionHandler((t, e) -> uncaughtRef.set(e))
            .start(() -> {
                try {
                    waitInsideHelper(lock2, entering2);
                } catch (InterruptedException e) {
                    throw new RuntimeException("propagated", e);
                }
            });
        entering2.await();
        Thread.sleep(30);
        vt2.interrupt();
        vt2.join(5000);
        Throwable uncaught = uncaughtRef.get();
        if (!(uncaught instanceof RuntimeException) || !(uncaught.getCause() instanceof InterruptedException)) {
            throw new AssertionError("expected RuntimeException(InterruptedException), got: " + uncaught);
        }
        return "ok";
    }
}
"#;

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[expect(clippy::panic_in_result_fn, reason = "integration test assertions")]
async fn virtual_thread_wait_interrupt_caught_and_uncaught_stack_trace() -> Result<()> {
    let temp =
        tempfile::tempdir().map_err(|e| ristretto_vm::Error::InternalError(e.to_string()))?;
    let source_path = temp.path().join("VtWaitInterruptTest.java");
    std::fs::write(&source_path, VT_WAIT_INTERRUPT_SOURCE)
        .map_err(|e| ristretto_vm::Error::InternalError(e.to_string()))?;

    let probe_config = ConfigurationBuilder::new()
        .java_version(ristretto_vm::DEFAULT_JAVA_VERSION)
        .interpreted(true)
        .build()?;
    let probe_vm = VM::new(probe_config).await?;
    let javac = probe_vm.java_home().join("bin").join("javac");
    drop(probe_vm);

    let output = std::process::Command::new(&javac)
        .arg("-g")
        .arg("-d")
        .arg(temp.path())
        .arg(&source_path)
        .output()
        .map_err(|e| ristretto_vm::Error::InternalError(format!("javac failed: {e}")))?;
    assert!(
        output.status.success(),
        "javac failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let config = ConfigurationBuilder::new()
        .java_version(ristretto_vm::DEFAULT_JAVA_VERSION)
        .class_path(ClassPath::from(&[temp.path()]))
        .interpreted(true)
        .build()?;
    let vm = VM::new(config).await?;
    let result = vm
        .try_invoke(
            "VtWaitInterruptTest",
            "run()Ljava/lang/String;",
            &[] as &[Value],
        )
        .await?;
    assert_eq!(result.as_string()?, "ok");
    Ok(())
}

#[cfg(any(
    all(
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ),
        target_endian = "little",
        not(any(
            target_os = "dragonfly",
            target_os = "solaris",
            all(target_os = "windows", target_arch = "aarch64")
        ))
    ),
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
#[expect(
    clippy::panic_in_result_fn,
    reason = "integration assertions report invariant failures while setup errors propagate"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jit_monitor_enter_exit_and_exception_unwind() -> Result<()> {
    let gc = GarbageCollector::with_config(
        ristretto_gc::Configuration::builder()
            .threads(2)
            .max_heap_bytes(32 * 1024 * 1024)
            .build(),
    );
    let mut config = ConfigurationBuilder::new()
        .garbage_collector(gc.clone())
        .batch_compilation(false)
        .interpreted(false)
        .class_path(class_path().await?);
    if let Ok(home) = std::env::var("RISTRETTO_GC_JAVA_HOME") {
        config = config.java_home(home.into());
    }
    let vm = VM::new(config.build()?).await?;
    assert!(vm.is_jit_enabled());
    let thread = Thread::new(&Arc::downgrade(&vm), 444);
    let class = vm.class("PortableMonitor").await?;
    let method = class.try_get_method("spin", "([I)V")?;
    assert!(
        ristretto_jit::rejection_in(class.class_file(), method.definition()).is_none(),
        "monitorenter/monitorexit method must be JIT-eligible"
    );

    // Normal exit releases both re-entrant monitor acquisitions.
    let array = Value::try_new_object_async(&gc, Reference::IntArray(vec![1])).await?;
    let lock = monitor(&vm, &array)?;
    assert_eq!(thread.execute(&class, &method, &[array]).await?, None);
    assert!(!lock.is_owned_by(thread.id()));
    lock.acquire(999).await?;
    assert!(lock.release(999)?);

    // Exception unwind (ArrayIndexOutOfBoundsException on empty array) runs the finally
    // handler and releases both nested monitors.
    let empty = Value::try_new_object_async(&gc, Reference::IntArray(vec![])).await?;
    let lock = monitor(&vm, &empty)?;
    let result = thread.execute(&class, &method, &[empty]).await;
    assert!(
        matches!(result, Err(ristretto_vm::Error::Throwable(_))),
        "{result:?}"
    );
    assert!(!lock.is_owned_by(thread.id()));
    lock.acquire(999).await?;
    assert!(lock.release(999)?);
    Ok(())
}

#[cfg(any(
    all(
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        ),
        target_endian = "little",
        not(any(
            target_os = "dragonfly",
            target_os = "solaris",
            all(target_os = "windows", target_arch = "aarch64")
        ))
    ),
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
))]
#[expect(
    clippy::panic_in_result_fn,
    reason = "integration assertions report invariant failures while setup errors propagate"
)]
#[test]
fn jit_daemon_reference_processing_does_not_hang_runtime_shutdown() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let weak_vm = runtime.block_on(async {
        let gc = GarbageCollector::with_config(
            ristretto_gc::Configuration::builder()
                .threads(2)
                .max_heap_bytes(32 * 1024 * 1024)
                .build(),
        );
        let mut config = ConfigurationBuilder::new()
            .garbage_collector(gc.clone())
            .interpreted(false);
        if let Ok(home) = std::env::var("RISTRETTO_GC_JAVA_HOME") {
            config = config.java_home(home.into());
        }
        let vm = VM::new(config.build()?).await?;
        assert!(vm.is_jit_enabled());

        // Trigger > 16 GC cycles with enqueued WeakReferences so `Reference.processPendingReferences`
        // and `ReferenceQueue`/`NativeReferenceQueue` exceed the tiered compilation threshold.
        let mut refs = Vec::new();
        for _ in 0..24 {
            let obj = vm.object("java/lang/Object", "", &[] as &[Value]).await?;
            let weak = vm
                .object("java/lang/ref/WeakReference", "Ljava/lang/Object;", &[obj])
                .await?;
            refs.push(weak);
            vm.invoke("java/lang/System", "gc()V", &[] as &[Value])
                .await?;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        drop(refs);
        let weak_vm = Arc::downgrade(&vm);
        drop(vm);
        Ok::<_, ristretto_vm::Error>(weak_vm)
    })?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while weak_vm.strong_count() > 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let vm_dropped = weak_vm.strong_count() == 0;
    runtime.shutdown_timeout(std::time::Duration::from_secs(5));
    assert!(
        vm_dropped,
        "VM must drop once caller drops Arc<VM> instead of being pinned by a JIT-parked daemon thread"
    );
    Ok(())
}
