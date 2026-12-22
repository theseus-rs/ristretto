//! Keeps cooperative Java tasks alive across WASI host calls.
use std::future::Future;

#[derive(Clone, Copy, Debug)]
pub(crate) struct LocalScheduler {
    #[cfg(target_os = "wasi")]
    id: u64,
}

#[cfg(target_os = "wasi")]
mod wasi {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;
    use tokio::task::LocalSet;

    #[cfg(target_feature = "atomics")]
    compile_error!("WASI LocalScheduler requires single-threaded wasm (without atomics)");

    pub(super) struct WasmGlobal<T>(T);

    #[expect(
        unsafe_code,
        reason = "wasm32-wasip3 without atomics is single-threaded. Scheduler state must outlive the thread-local storage destroyed on return from each component export."
    )]
    // SAFETY: Compilation fails above if `target_feature = "atomics"` is enabled, so only a single
    // thread accesses this static inside a Wasm instance.
    unsafe impl<T> Sync for WasmGlobal<T> {}

    impl<T> WasmGlobal<T> {
        pub(super) const fn new(value: T) -> Self {
            Self(value)
        }

        pub(super) fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
            f(&self.0)
        }
    }

    pub(super) static SETS: WasmGlobal<RefCell<BTreeMap<u64, Rc<LocalSet>>>> =
        WasmGlobal::new(RefCell::new(BTreeMap::new()));
    pub(super) static ACTIVE: WasmGlobal<Cell<Option<u64>>> = WasmGlobal::new(Cell::new(None));

    pub(super) struct Active(pub(super) Option<u64>);
    impl Drop for Active {
        fn drop(&mut self) {
            ACTIVE.with(|active| active.set(self.0));
        }
    }
}

impl LocalScheduler {
    pub(crate) fn new() -> Self {
        #[cfg(target_os = "wasi")]
        {
            static NEXT: portable_atomic::AtomicU64 = portable_atomic::AtomicU64::new(1);
            Self {
                id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            }
        }
        #[cfg(not(target_os = "wasi"))]
        {
            Self {}
        }
    }

    #[cfg(not(target_os = "wasi"))]
    pub(crate) async fn run<F: Future>(&self, future: F) -> F::Output {
        future.await
    }

    #[cfg(target_os = "wasi")]
    pub(crate) fn run<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<F> {
        let id = self.id;
        // Box before constructing the wrapper future: Java bootstrap futures are large,
        // and WASI has a smaller stack than native runtimes.
        let future = Box::pin(future);
        async move {
            if wasi::ACTIVE.with(|active| active.get() == Some(id)) {
                return future.await;
            }
            let local = wasi::SETS.with(|sets| {
                sets.borrow_mut()
                    .entry(id)
                    .or_insert_with(|| std::rc::Rc::new(tokio::task::LocalSet::new()))
                    .clone()
            });
            let mut run = std::pin::pin!(local.run_until(async {
                // Even an immediately ready host invocation must give queued reference
                // handlers and finalizers an opportunity to run.
                tokio::task::yield_now().await;
                future.await
            }));
            std::future::poll_fn(|context| {
                let _active = wasi::Active(wasi::ACTIVE.with(|active| active.replace(Some(id))));
                run.as_mut().poll(context)
            })
            .await
        }
    }

    #[cfg(target_os = "wasi")]
    pub(crate) fn spawn_local(&self, future: ristretto_types::BoxFuture<'static, ()>) {
        let local = wasi::SETS.with(|sets| {
            sets.borrow_mut()
                .entry(self.id)
                .or_insert_with(|| std::rc::Rc::new(tokio::task::LocalSet::new()))
                .clone()
        });
        local.spawn_local(future);
    }

    #[cfg_attr(
        not(target_os = "wasi"),
        expect(
            clippy::unused_self,
            reason = "uniform scheduler lifecycle across platforms"
        )
    )]
    pub(crate) fn close(self) {
        #[cfg(target_os = "wasi")]
        {
            let removed = wasi::SETS.with(|sets| sets.borrow_mut().remove(&self.id));
            // Dropping the LocalSet cancels its remaining futures and releases GC roots.
            drop(removed);
        }
    }
}

#[cfg(all(test, target_os = "wasi"))]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[tokio::test]
    async fn daemon_futures_survive_host_calls_and_drop_at_shutdown() {
        struct Cleanup(Rc<Cell<bool>>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let scheduler = LocalScheduler::new();
        let completed = Rc::new(Cell::new(false));
        let dropped = Rc::new(Cell::new(false));
        let (send, receive) = tokio::sync::oneshot::channel();
        let task_completed = completed.clone();
        let cleanup = Cleanup(dropped.clone());
        scheduler
            .run(async move {
                tokio::task::spawn_local(async move {
                    let _cleanup = cleanup;
                    let _ = receive.await;
                    task_completed.set(true);
                    std::future::pending::<()>().await;
                });
            })
            .await;
        assert!(!dropped.get());
        send.send(()).expect("task survives host return");
        scheduler.run(async {}).await;
        assert!(completed.get());
        assert!(!dropped.get());
        scheduler.close();
        assert!(dropped.get());
    }
}
