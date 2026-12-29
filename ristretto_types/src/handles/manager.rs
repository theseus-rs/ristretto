use crate::Result;
use ahash::AHashMap;
use std::borrow::Borrow;
use std::hash::Hash;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll};
use tokio::sync::{Notify, RwLock, RwLockMappedWriteGuard, RwLockReadGuard, RwLockWriteGuard};

#[derive(Debug)]
struct Reservations<K, V> {
    // Only allocate a notification when there is contention on this key.
    active: AHashMap<K, Option<Arc<Notify>>>,
    returned: AHashMap<K, V>,
}

struct Reservation<'a, K: Copy + Eq + Hash, V> {
    handles: &'a RwLock<AHashMap<K, V>>,
    pending: &'a Mutex<Reservations<K, V>>,
    key: K,
    value: Option<V>,
}

impl<K: Copy + Eq + Hash, V> Deref for Reservation<'_, K, V> {
    type Target = V;

    #[expect(clippy::expect_used, reason = "only Drop takes the leased value")]
    fn deref(&self) -> &V {
        self.value.as_ref().expect("live handle")
    }
}

impl<K: Copy + Eq + Hash, V> DerefMut for Reservation<'_, K, V> {
    #[expect(clippy::expect_used, reason = "only Drop takes the leased value")]
    fn deref_mut(&mut self) -> &mut V {
        self.value.as_mut().expect("live handle")
    }
}

impl<K: Copy + Eq + Hash, V> Drop for Reservation<'_, K, V> {
    fn drop(&mut self) {
        let Some(value) = self.value.take() else {
            return;
        };
        // Completion and cancellation must never wait for an unrelated guard.
        // If the registry is busy, the next access to this key restores it.
        let mut handles = self.handles.try_write().ok();
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(map) = &mut handles {
            map.insert(self.key, value);
            if !pending.returned.is_empty() {
                map.extend(pending.returned.drain());
            }
        } else {
            pending.returned.insert(self.key, value);
        }
        let notify = pending.active.remove(&self.key).flatten();
        drop(pending);
        drop(handles);
        if let Some(notify) = notify {
            notify.notify_waiters();
        }
    }
}

/// Handles for operating system resources, such as files or sockets.
#[derive(Debug, Default)]
pub struct HandleManager<K, V>
where
    K: Eq + Hash,
    V: Send + Sync,
{
    handles: Arc<RwLock<AHashMap<K, V>>>,
    pending: OnceLock<Mutex<Reservations<K, V>>>,
}

impl<K, V> HandleManager<K, V>
where
    K: Eq + Hash,
    V: Send + Sync,
{
    /// Creates a new `Handles` instance.
    #[must_use]
    pub fn new() -> Self {
        Self {
            handles: Arc::new(RwLock::new(AHashMap::default())),
            pending: OnceLock::new(),
        }
    }

    async fn lock_read_for<Q>(&self, key: Option<&Q>) -> RwLockReadGuard<'_, AHashMap<K, V>>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        loop {
            let guard = self.handles.read().await;
            let Some(pending) = self.pending.get() else {
                return guard;
            };
            // Check under both locks so a competing lease cannot race the lookup.
            let waiter = {
                let mut state = pending.lock().unwrap_or_else(PoisonError::into_inner);
                let active = match key {
                    Some(key) => state.active.get_mut(key),
                    None => state.active.values_mut().next(),
                };
                if let Some(notify) = active {
                    Some(
                        notify
                            .get_or_insert_with(Arc::default)
                            .clone()
                            .notified_owned(),
                    )
                } else if key.map_or_else(
                    || state.returned.is_empty(),
                    |key| !state.returned.contains_key(key),
                ) {
                    return guard;
                } else {
                    None
                }
            };
            drop(guard);
            if let Some(waiter) = waiter {
                waiter.await;
            } else {
                let mut handles = self.handles.write().await;
                let mut state = pending.lock().unwrap_or_else(PoisonError::into_inner);
                handles.extend(state.returned.drain());
            }
        }
    }

    async fn lock_write_for<Q>(&self, key: Option<&Q>) -> RwLockWriteGuard<'_, AHashMap<K, V>>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        loop {
            let mut guard = self.handles.write().await;
            let Some(pending) = self.pending.get() else {
                return guard;
            };
            // Check under both locks so a competing lease cannot race the lookup.
            let waiter = {
                let mut state = pending.lock().unwrap_or_else(PoisonError::into_inner);
                let active = match key {
                    Some(key) => state.active.get_mut(key),
                    None => state.active.values_mut().next(),
                };
                if let Some(notify) = active {
                    Some(
                        notify
                            .get_or_insert_with(Arc::default)
                            .clone()
                            .notified_owned(),
                    )
                } else {
                    if !state.returned.is_empty() {
                        guard.extend(state.returned.drain());
                    }
                    return guard;
                }
            };
            drop(guard);
            if let Some(waiter) = waiter {
                waiter.await;
            }
        }
    }

    /// Non-blocking synchronous lookup for fast-sync intrinsics. Returns `None` if a lease table is
    /// active or the handle map read lock is contended so the caller can fall back to `get().await`.
    pub fn try_with_sync<Q, R>(&self, key: &Q, f: impl FnOnce(&V) -> R) -> Option<Option<R>>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        if self.pending.get().is_some() {
            return None;
        }
        let guard = self.handles.try_read().ok()?;
        Some(guard.get(key).map(f))
    }

    /// Takes exclusive access to a single handle without retaining the registry
    /// lock across I/O. The key stays reserved until the guard is dropped, even
    /// if the task is cancelled. Returns `None` for a missing key.
    pub async fn lease(&self, key: K) -> Option<impl DerefMut<Target = V> + '_>
    where
        K: Copy,
    {
        let mut handles = self.lock_write_for(Some(&key)).await;
        let (key, value) = handles.remove_entry(&key)?;
        let pending = self.pending.get_or_init(|| {
            Mutex::new(Reservations {
                active: AHashMap::default(),
                returned: AHashMap::default(),
            })
        });
        pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .insert(key, None);
        Some(Reservation {
            handles: &self.handles,
            pending,
            key,
            value: Some(value),
        })
    }

    /// Polls an operation with exclusive access to one handle. While pending,
    /// the operation reserves that key (including against removal or reuse)
    /// but releases the registry lock so other keys can make progress.
    /// Returns `None` for a missing key. Dropping the future releases the reservation.
    pub async fn poll_mut<R>(
        &self,
        key: K,
        mut operation: impl FnMut(&mut V, &mut Context<'_>) -> Poll<R>,
    ) -> Option<R>
    where
        K: Copy,
    {
        let mut handle = self.lease(key).await?;
        Some(std::future::poll_fn(|cx| operation(&mut handle, cx)).await)
    }

    /// Inserts a handle into the collection.
    ///
    /// # Errors
    /// Returns an error if the handle cannot be inserted.
    pub async fn insert(&self, key: K, handle: V) -> Result<()> {
        let mut handles = self.lock_write_for(Some(&key)).await;
        handles.insert(key, handle);
        Ok(())
    }

    /// Retrieves a handle by its key.
    pub async fn get<Q>(&self, key: &Q) -> Option<RwLockReadGuard<'_, V>>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        let guard = self.lock_read_for(Some(key)).await;
        RwLockReadGuard::try_map(guard, |handles| handles.get(key)).ok()
    }

    /// Retrieves a mutable handle by its key.
    pub async fn get_mut<Q>(&self, key: &Q) -> Option<RwLockMappedWriteGuard<'_, V>>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        let guard = self.lock_write_for(Some(key)).await;
        RwLockWriteGuard::try_map(guard, |handles| handles.get_mut(key)).ok()
    }

    /// Removes a handle by its key.
    pub async fn remove<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: ?Sized + Hash + Eq,
    {
        let mut handles = self.lock_write_for(Some(key)).await;
        handles.remove(key)
    }

    /// Returns a read lock on the handles.
    pub async fn read(&self) -> RwLockReadGuard<'_, AHashMap<K, V>> {
        self.lock_read_for(None::<&K>).await
    }

    /// Returns a write lock on the handles.
    pub async fn write(&self) -> RwLockWriteGuard<'_, AHashMap<K, V>> {
        self.lock_write_for(None::<&K>).await
    }

    /// Attempts to acquire a read lock synchronously (non-blocking).
    /// Returns `None` if a write lock, an active handle reservation, or a pending returned handle
    /// requiring an exclusive drain is currently held.
    #[must_use]
    pub fn try_read_sync(&self) -> Option<RwLockReadGuard<'_, AHashMap<K, V>>> {
        let guard = self.handles.try_read().ok()?;
        if let Some(pending) = self.pending.get() {
            let state = pending.try_lock().ok()?;
            if !state.active.is_empty() {
                return None;
            }
            if !state.returned.is_empty() {
                drop(state);
                drop(guard);
                return self.try_write_sync().map(RwLockWriteGuard::downgrade);
            }
        }
        Some(guard)
    }

    /// Attempts to acquire a write lock synchronously (non-blocking).
    /// Returns `None` if the lock or a handle reservation is currently held.
    #[must_use]
    pub fn try_write_sync(&self) -> Option<RwLockWriteGuard<'_, AHashMap<K, V>>> {
        let mut guard = self.handles.try_write().ok()?;
        if let Some(pending) = self.pending.get() {
            let mut state = pending.try_lock().ok()?;
            if !state.active.is_empty() {
                return None;
            }
            guard.extend(state.returned.drain());
        }
        Some(guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Result;

    #[tokio::test]
    async fn pending_operation_finishes_while_another_handle_is_locked() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1, 10).await?;
        manager.insert(2, 20).await?;
        let mut operation = std::pin::pin!(manager.poll_mut(1, |value, _| {
            *value += 1;
            if *value == 11 {
                Poll::Pending
            } else {
                Poll::Ready(*value)
            }
        }));
        std::future::poll_fn(|cx| {
            assert!(operation.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let other = manager.get_mut(&2).await.unwrap();
        std::future::poll_fn(|cx| {
            assert_eq!(operation.as_mut().poll(cx), Poll::Ready(Some(12)));
            Poll::Ready(())
        })
        .await;
        drop(other);
        assert_eq!(manager.try_read_sync().unwrap().get(&1), Some(&12));
        assert_eq!(manager.remove(&1).await, Some(12));
        Ok(())
    }

    #[tokio::test]
    async fn cancelling_with_an_unrelated_guard_restores_the_handle() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1, String::from("a")).await?;
        manager.insert(2, String::from("b")).await?;
        let mut operation = Box::pin(manager.poll_mut(1, |value, _| {
            value.push('!');
            Poll::<()>::Pending
        }));
        let mut close = std::pin::pin!(manager.remove(&1));
        std::future::poll_fn(|cx| {
            assert!(operation.as_mut().poll(cx).is_pending());
            assert!(close.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let other = manager.get(&2).await.unwrap();
        drop(operation);
        drop(other);
        assert_eq!(close.await.as_deref(), Some("a!"));
        assert_eq!(manager.read().await.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn pending_operation_serializes_replacement_and_bulk_access() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1, 10).await?;
        manager.insert(2, 20).await?;
        let mut ready = false;
        let mut operation = std::pin::pin!(manager.poll_mut(1, |value, _| {
            if ready {
                Poll::Ready(*value)
            } else {
                ready = true;
                Poll::Pending
            }
        }));
        let mut replace = std::pin::pin!(manager.insert(1, 11));
        let mut bulk = std::pin::pin!(manager.read());
        std::future::poll_fn(|cx| {
            assert!(operation.as_mut().poll(cx).is_pending());
            assert!(replace.as_mut().poll(cx).is_pending());
            assert!(bulk.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        assert!(manager.try_read_sync().is_none());
        assert!(manager.try_write_sync().is_none());
        *manager.get_mut(&2).await.unwrap() = 21;
        assert_eq!(operation.await, Some(10));
        replace.await?;
        assert_eq!(bulk.await.get(&1), Some(&11));
        assert_eq!(manager.try_read_sync().unwrap().get(&2), Some(&21));
        assert!(manager.try_write_sync().is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_new() {
        let manager: HandleManager<u64, String> = HandleManager::new();
        let guard = manager.read().await;
        assert!(guard.is_empty());
    }

    #[tokio::test]
    async fn test_default() {
        let manager: HandleManager<u64, String> = HandleManager::default();
        let guard = manager.read().await;
        assert!(guard.is_empty());
    }

    #[tokio::test]
    async fn test_insert_and_get() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1u64, "hello".to_string()).await?;
        let value = manager.get(&1u64).await;
        assert!(value.is_some());
        assert_eq!(&*value.unwrap(), "hello");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_missing_key() {
        let manager: HandleManager<u64, String> = HandleManager::new();
        assert!(manager.get(&42u64).await.is_none());
    }

    #[tokio::test]
    async fn test_insert_and_get_mut() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1u64, "hello".to_string()).await?;
        let mut value = manager.get_mut(&1u64).await.unwrap();
        *value = "world".to_string();
        drop(value);
        let value = manager.get(&1u64).await.unwrap();
        assert_eq!(&*value, "world");
        Ok(())
    }

    #[tokio::test]
    async fn test_get_mut_missing_key() {
        let manager: HandleManager<u64, String> = HandleManager::new();
        assert!(manager.get_mut(&42u64).await.is_none());
    }

    #[tokio::test]
    async fn test_remove() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1u64, "hello".to_string()).await?;
        let removed = manager.remove(&1u64).await;
        assert_eq!(removed, Some("hello".to_string()));
        assert!(manager.get(&1u64).await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn test_remove_missing_key() {
        let manager: HandleManager<u64, String> = HandleManager::new();
        assert!(manager.remove(&42u64).await.is_none());
    }

    #[tokio::test]
    async fn test_read() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1u64, "hello".to_string()).await?;
        let guard = manager.read().await;
        assert!(guard.contains_key(&1u64));
        assert_eq!(guard.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_write() -> Result<()> {
        let manager: HandleManager<u64, String> = HandleManager::new();
        let mut guard = manager.write().await;
        guard.insert(1u64, "hello".to_string());
        assert!(guard.contains_key(&1u64));
        guard.remove(&1u64);
        assert!(!guard.contains_key(&1u64));
        Ok(())
    }

    #[tokio::test]
    async fn test_try_write_sync() {
        let manager: HandleManager<u64, String> = HandleManager::new();
        let guard = manager.try_write_sync();
        assert!(guard.is_some());
        drop(guard);

        let read_guard = manager.read().await;
        assert!(manager.try_write_sync().is_none());
        drop(read_guard);
        assert!(manager.try_write_sync().is_some());
    }

    #[tokio::test]
    async fn test_multiple_inserts() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert("a".to_string(), 1u64).await?;
        manager.insert("b".to_string(), 2u64).await?;
        manager.insert("c".to_string(), 3u64).await?;
        assert_eq!(&*manager.get("a").await.unwrap(), &1u64);
        assert_eq!(&*manager.get("b").await.unwrap(), &2u64);
        assert_eq!(&*manager.get("c").await.unwrap(), &3u64);
        Ok(())
    }

    #[tokio::test]
    async fn test_insert_overwrite() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1u64, "first".to_string()).await?;
        manager.insert(1u64, "second".to_string()).await?;
        let value = manager.get(&1u64).await.unwrap();
        assert_eq!(&*value, "second");
        Ok(())
    }

    #[tokio::test]
    async fn reservation_drop_drains_previously_parked_returns() -> Result<()> {
        let manager = HandleManager::new();
        manager.insert(1, 10).await?;
        manager.insert(2, 20).await?;
        manager.insert(3, 30).await?;

        let lease1 = manager.lease(1).await.unwrap();
        let lease2 = manager.lease(2).await.unwrap();
        // Hold an unrelated read guard so dropping `lease1` parks key 1 in `pending.returned`.
        let other = manager.get(&3).await.unwrap();
        drop(lease1);
        drop(other);
        // Dropping `lease2` with an uncontended registry should restore both key 2 and parked key 1.
        drop(lease2);

        let other_read = manager.get(&3).await.unwrap();
        let sync_read = manager
            .try_read_sync()
            .expect("no parked returns left to require exclusive drain");
        assert_eq!(sync_read.get(&1), Some(&10));
        assert_eq!(sync_read.get(&2), Some(&20));
        assert_eq!(sync_read.get(&3), Some(&30));
        drop(sync_read);
        drop(other_read);
        Ok(())
    }

    #[tokio::test]
    async fn test_debug() {
        let manager: HandleManager<u64, String> = HandleManager::new();
        let debug = format!("{manager:?}");
        assert!(debug.contains("HandleManager"));
    }

    #[tokio::test]
    async fn test_try_with_sync_and_lease_contention_paths() -> Result<()> {
        let manager: HandleManager<u64, String> = HandleManager::new();
        manager.insert(1, "alpha".to_string()).await?;
        manager.insert(2, "beta".to_string()).await?;

        // Fast sync lookup succeeds before any lease table is initialized.
        assert_eq!(manager.try_with_sync(&1, String::len), Some(Some(5)));
        assert_eq!(manager.try_with_sync(&99, String::len), Some(None));
        // Contended write lock causes try_with_sync to return None.
        let write_guard = manager.write().await;
        assert_eq!(manager.try_with_sync(&1, String::len), None);
        drop(write_guard);

        // Lease key 1 and exercise Deref + DerefMut on Reservation.
        let mut lease = manager.lease(1).await.expect("lease");
        assert_eq!(&*lease, "alpha");
        lease.push('!');
        // Once pending table is initialized, try_with_sync returns None.
        assert_eq!(manager.try_with_sync(&2, String::len), None);

        // Concurrent read & write wait for active lease on key 1.
        let mgr_ref = &manager;
        let read_fut = mgr_ref.get(&1);
        tokio::pin!(read_fut);
        tokio::select! {
            biased;
            _ = &mut read_fut => panic!("read completed while leased"),
            () = tokio::task::yield_now() => {}
        }

        // Hold an unrelated read guard while dropping lease so key 1 is parked in `returned`.
        let other = manager.get(&2).await.expect("key 2");
        drop(lease);
        drop(other);

        // Resuming read_fut triggers the `else` branch in lock_read_for draining `returned`.
        let val = read_fut.await.expect("restored key 1");
        assert_eq!(&*val, "alpha!");
        drop(val);

        // Lease key 1 again and contend a write_for(None) (`write()`) against the active lease.
        let lease2 = manager.lease(1).await.expect("lease 2");
        let write_fut = mgr_ref.write();
        tokio::pin!(write_fut);
        tokio::select! {
            biased;
            _ = &mut write_fut => panic!("write completed while leased"),
            () = tokio::task::yield_now() => {}
        }
        drop(lease2);
        let guard = write_fut.await;
        assert_eq!(guard.get(&1).map(String::as_str), Some("alpha!"));
        drop(guard);

        // Exercise try_read_sync and try_write_sync with active lease and parked `returned` entry.
        let lease3 = manager.lease(1).await.expect("lease 3");
        assert!(manager.try_read_sync().is_none());
        assert!(manager.try_write_sync().is_none());
        let hold_read = manager.get(&2).await.expect("hold key 2");
        drop(lease3);
        drop(hold_read);
        // Key 1 is now parked in `returned`; try_read_sync drains via try_write_sync downgrade.
        let sync_read = manager.try_read_sync().expect("drain via try_read_sync");
        assert_eq!(sync_read.get(&1).map(String::as_str), Some("alpha!"));
        drop(sync_read);

        // Park again and drain via lock_write_for (`write()`).
        let lease4 = manager.lease(1).await.expect("lease 4");
        let hold_read2 = manager.get(&2).await.expect("hold key 2 again");
        drop(lease4);
        drop(hold_read2);
        let write_guard2 = manager.write().await;
        assert_eq!(write_guard2.get(&1).map(String::as_str), Some("alpha!"));
        drop(write_guard2);

        // Drain via try_write_sync directly.
        let lease5 = manager.lease(1).await.expect("lease 5");
        let hold_read3 = manager.get(&2).await.expect("hold key 2 third");
        drop(lease5);
        drop(hold_read3);
        let sync_write = manager.try_write_sync().expect("drain via try_write_sync");
        assert_eq!(sync_write.get(&1).map(String::as_str), Some("alpha!"));
        Ok(())
    }
}
