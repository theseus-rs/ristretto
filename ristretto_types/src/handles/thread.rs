use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::task::JoinHandle;

/// Represents a handle to a thread.
#[derive(Debug)]
pub struct ThreadHandle<T: Send + Sync> {
    pub thread: Arc<T>,
    /// Whether this thread is a daemon thread. Daemon threads do not prevent the VM from exiting.
    pub daemon: bool,
    /// The join handle for the thread, if it exists.
    #[cfg(not(target_family = "wasm"))]
    pub join_handle: Option<JoinHandle<()>>,
    /// Cancels the spawned task even while its `JoinHandle` is being awaited.
    #[cfg(not(target_family = "wasm"))]
    pub abort_handle: Option<tokio::task::AbortHandle>,
    /// Watch receiver that transitions to `true` when the spawned task exits.
    #[cfg(not(target_family = "wasm"))]
    pub completed: Option<tokio::sync::watch::Receiver<bool>>,
    /// Cancels a cooperatively scheduled wasm task during VM shutdown.
    #[cfg(target_family = "wasm")]
    pub abort_handle: Option<futures_util::future::AbortHandle>,
}

impl<T: Send + Sync> ThreadHandle<T> {
    /// Requests task cancellation without invalidating its owning GC handles.
    pub fn abort(&self) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(handle) = &self.abort_handle {
            handle.abort();
        } else if let Some(handle) = &self.join_handle {
            handle.abort();
        }
        #[cfg(target_family = "wasm")]
        if let Some(handle) = &self.abort_handle {
            handle.abort();
        }
    }
}

impl<T: Send + Sync> From<Arc<T>> for ThreadHandle<T> {
    fn from(thread: Arc<T>) -> Self {
        Self {
            thread,
            daemon: false,
            #[cfg(not(target_family = "wasm"))]
            join_handle: None,
            #[cfg(not(target_family = "wasm"))]
            abort_handle: None,
            #[cfg(not(target_family = "wasm"))]
            completed: None,
            #[cfg(target_family = "wasm")]
            abort_handle: None,
        }
    }
}

#[cfg(not(target_family = "wasm"))]
impl<T: Send + Sync> From<(Arc<T>, JoinHandle<()>, bool)> for ThreadHandle<T> {
    fn from((thread, join_handle, daemon): (Arc<T>, JoinHandle<()>, bool)) -> Self {
        let abort_handle = join_handle.abort_handle();
        Self {
            thread,
            daemon,
            join_handle: Some(join_handle),
            abort_handle: Some(abort_handle),
            completed: None,
        }
    }
}

impl<T: Send + Sync> TryInto<Arc<T>> for ThreadHandle<T> {
    type Error = crate::Error;

    fn try_into(self) -> Result<Arc<T>, Self::Error> {
        let Self { thread, .. } = self;
        Ok(thread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Debug;

    #[derive(Debug)]
    struct MockThread {
        id: u64,
    }

    #[test]
    fn test_thread_handle_from_arc() {
        let thread = Arc::new(MockThread { id: 1 });
        let handle: ThreadHandle<MockThread> = thread.into();
        assert_eq!(handle.thread.id, 1);
        assert!(!handle.daemon);
        #[cfg(not(target_family = "wasm"))]
        assert!(handle.join_handle.is_none());
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_thread_handle_from_tuple() {
        let thread = Arc::new(MockThread { id: 2 });
        let join_handle = tokio::spawn(async {});
        let handle: ThreadHandle<MockThread> = (thread, join_handle, true).into();
        assert_eq!(handle.thread.id, 2);
        assert!(handle.daemon);
        assert!(handle.join_handle.is_some());
        handle
            .join_handle
            .expect("join handle")
            .await
            .expect("join task");
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_thread_handle_from_tuple_non_daemon() {
        let thread = Arc::new(MockThread { id: 3 });
        let join_handle = tokio::spawn(async {});
        let handle: ThreadHandle<MockThread> = (thread, join_handle, false).into();
        assert!(!handle.daemon);
        assert!(handle.join_handle.is_some());
        handle
            .join_handle
            .expect("join handle")
            .await
            .expect("join task");
    }

    #[test]
    fn test_thread_handle_try_into() {
        let thread = Arc::new(MockThread { id: 42 });
        let handle: ThreadHandle<MockThread> = thread.into();
        let extracted: Arc<MockThread> = handle.try_into().expect("thread handle into arc");
        assert_eq!(extracted.id, 42);
    }

    #[test]
    fn test_thread_handle_debug() {
        let thread = Arc::new(MockThread { id: 1 });
        let handle: ThreadHandle<MockThread> = thread.into();
        let debug = format!("{handle:?}");
        assert!(debug.contains("ThreadHandle"));
        handle.abort();
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_thread_handle_abort_via_join_handle_fallback() {
        let thread = Arc::new(MockThread { id: 9 });
        let join_handle = tokio::spawn(async {
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        let handle = ThreadHandle {
            thread,
            daemon: true,
            join_handle: Some(join_handle),
            abort_handle: None,
            completed: None,
        };
        handle.abort();
        let res = handle.join_handle.expect("join").await;
        assert!(res.is_err());

        // Exercise abort via `abort_handle` directly.
        let thread2 = Arc::new(MockThread { id: 10 });
        let join_handle2 = tokio::spawn(async {
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        let handle2: ThreadHandle<MockThread> = (thread2, join_handle2, true).into();
        handle2.abort();
        assert!(handle2.join_handle.expect("join2").await.is_err());
    }
}
