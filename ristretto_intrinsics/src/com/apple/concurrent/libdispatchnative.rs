use ahash::AHashMap;
use parking_lot::Mutex;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM, method_resolution};
use std::sync::Arc;
use tokio::sync::oneshot;

const MAIN_QUEUE_HANDLE: i64 = 1;

enum QueueKind {
    /// Serial FIFO queue using a oneshot promise chain so submissions execute strictly in order.
    Serial(Mutex<Option<oneshot::Receiver<()>>>),
    /// Concurrent queue where tasks execute independently without serialization.
    Concurrent,
}

struct CompletionSignal(Option<oneshot::Sender<()>>);

impl Drop for CompletionSignal {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

struct DispatchRegistry {
    next_handle: AtomicI64,
    queues: RwLock<AHashMap<i64, Arc<QueueKind>>>,
}

impl DispatchRegistry {
    fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(|| {
            let mut queues = AHashMap::new();
            queues.insert(
                MAIN_QUEUE_HANDLE,
                Arc::new(QueueKind::Serial(Mutex::new(None))),
            );
            Self {
                next_handle: AtomicI64::new(MAIN_QUEUE_HANDLE + 1),
                queues: RwLock::new(queues),
            }
        })
    }

    fn create_queue(&self, kind: QueueKind) -> i64 {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.queues.write().insert(handle, Arc::new(kind));
        handle
    }

    fn get_queue(&self, handle: i64) -> Option<Arc<QueueKind>> {
        self.queues.read().get(&handle).cloned()
    }

    fn release_queue(&self, handle: i64) {
        if handle > MAIN_QUEUE_HANDLE {
            self.queues.write().remove(&handle);
        }
    }
}

fn enqueue_serial_slot(
    queue: &QueueKind,
) -> (Option<oneshot::Receiver<()>>, Option<CompletionSignal>) {
    match queue {
        QueueKind::Serial(tail) => {
            let (tx, rx) = oneshot::channel();
            let prev = tail.lock().replace(rx);
            (prev, Some(CompletionSignal(Some(tx))))
        }
        QueueKind::Concurrent => (None, None),
    }
}

async fn invoke_runnable<T: Thread + 'static>(thread: &Arc<T>, runnable: Value) -> Result<()> {
    let class = method_resolution::receiver_class(thread.as_ref(), &runnable).await?;
    let resolved = class.resolve_method("run", "()V")?;
    let _ = thread
        .execute(&resolved.declaring_class, &resolved.method, &[runnable])
        .await?;
    Ok(())
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeCreateConcurrentQueue(I)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_create_concurrent_queue<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _priority = parameters.pop_int()?;
    let vm = thread.vm()?;
    let handle = DispatchRegistry::for_vm(&*vm)?.create_queue(QueueKind::Concurrent);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeCreateSerialQueue(Ljava/lang/String;)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_create_serial_queue<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _name = parameters.pop_reference()?;
    let vm = thread.vm()?;
    let handle = DispatchRegistry::for_vm(&*vm)?.create_queue(QueueKind::Serial(Mutex::new(None)));
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeExecuteAsync(JLjava/lang/Runnable;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn native_execute_async<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let runnable_ref = parameters.pop_reference()?;
    let queue_handle = parameters.pop_long()?;

    let Some(runnable_obj) = runnable_ref else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let Some(queue) = DispatchRegistry::for_vm(&*vm)?.get_queue(queue_handle) else {
        return Ok(None);
    };
    let runnable = Value::Object(Some(runnable_obj));
    let (prev, signal) = enqueue_serial_slot(&queue);

    #[cfg(not(target_family = "wasm"))]
    {
        let worker_id = vm.next_thread_id()?;
        let worker_thread = vm.create_thread(worker_id)?;
        let caller_thread_obj = thread.java_object().await;
        if !caller_thread_obj.is_null() {
            worker_thread.set_java_object(caller_thread_obj).await;
        }
        let keep_vm = vm.clone();
        tokio::spawn(async move {
            let _keep_vm = keep_vm;
            let _signal = signal;
            if let Some(prev_rx) = prev {
                let _ = prev_rx.await;
            }
            let _ = invoke_runnable(&worker_thread, runnable).await;
        });
    }

    #[cfg(target_family = "wasm")]
    {
        let _signal = signal;
        if let Some(prev_rx) = prev {
            let _ = prev_rx.await;
        }
        let _ = invoke_runnable(&thread, runnable).await;
    }

    Ok(None)
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeExecuteSync(JLjava/lang/Runnable;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn native_execute_sync<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let runnable_ref = parameters.pop_reference()?;
    let queue_handle = parameters.pop_long()?;

    let Some(runnable_obj) = runnable_ref else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let Some(queue) = DispatchRegistry::for_vm(&*vm)?.get_queue(queue_handle) else {
        return Ok(None);
    };
    let (prev, _signal) = enqueue_serial_slot(&queue);
    if let Some(prev_rx) = prev {
        let _ = prev_rx.await;
    }
    invoke_runnable(&thread, Value::Object(Some(runnable_obj))).await?;
    Ok(None)
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeGetMainQueue()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_get_main_queue<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = DispatchRegistry::for_vm(&*vm)?;
    Ok(Some(Value::Long(MAIN_QUEUE_HANDLE)))
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeIsDispatchSupported()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_is_dispatch_supported<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "com/apple/concurrent/LibDispatchNative.nativeReleaseQueue(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn native_release_queue<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let queue_handle = parameters.pop_long()?;
    let vm = thread.vm()?;
    DispatchRegistry::for_vm(&*vm)?.release_queue(queue_handle);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_dispatch_lifecycle() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(
            native_is_dispatch_supported(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        let main_q = native_get_main_queue(thread.clone(), Parameters::default())?
            .expect("main queue")
            .as_i64()?;
        assert_eq!(main_q, MAIN_QUEUE_HANDLE);

        let concurrent_q =
            native_create_concurrent_queue(thread.clone(), Parameters::new(vec![Value::Int(0)]))?
                .expect("concurrent queue")
                .as_i64()?;
        assert!(concurrent_q > MAIN_QUEUE_HANDLE);

        let serial_q =
            native_create_serial_queue(thread.clone(), Parameters::new(vec![Value::Object(None)]))?
                .expect("serial queue")
                .as_i64()?;
        assert!(serial_q > concurrent_q);

        assert_eq!(
            native_execute_async(
                thread.clone(),
                Parameters::new(vec![Value::Long(serial_q), Value::Object(None)]),
            )
            .await?,
            None
        );
        assert_eq!(
            native_execute_sync(
                thread.clone(),
                Parameters::new(vec![Value::Long(serial_q), Value::Object(None)]),
            )
            .await?,
            None
        );

        let thread_class = thread.class("java/lang/Thread").await?;
        let runnable = Value::new_object(
            vm.garbage_collector(),
            ristretto_classloader::Reference::Object(ristretto_classloader::Object::new(
                thread_class,
            )?),
        );
        assert_eq!(
            native_execute_sync(
                thread.clone(),
                Parameters::new(vec![Value::Long(serial_q), runnable.clone()]),
            )
            .await?,
            None
        );
        assert_eq!(
            native_execute_async(
                thread.clone(),
                Parameters::new(vec![Value::Long(concurrent_q), runnable]),
            )
            .await?,
            None
        );

        assert_eq!(
            native_release_queue(thread.clone(), Parameters::new(vec![Value::Long(serial_q)]))?,
            None
        );
        assert_eq!(
            native_release_queue(thread, Parameters::new(vec![Value::Long(concurrent_q)]))?,
            None
        );
        Ok(())
    }
}
