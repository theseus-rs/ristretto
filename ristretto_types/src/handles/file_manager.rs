use super::{FileHandle, HandleManager};
use crate::Result;
use std::sync::Arc;
use tokio::sync::{
    OwnedRwLockMappedWriteGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock,
};

/// A live entry in [`FileHandleManager`].
///
/// Holding a clone pins the original descriptor identity without holding its
/// I/O lock, so a close cannot be confused with a later file reusing the same
/// numeric descriptor.
#[derive(Clone, Debug)]
pub struct FileEntry(Arc<RwLock<Option<FileHandle>>>);

impl FileEntry {
    /// Borrows this entry for an exclusive operation, returning `None` if it
    /// was already closed.
    pub async fn write(
        &self,
    ) -> Option<OwnedRwLockMappedWriteGuard<Option<FileHandle>, FileHandle>> {
        OwnedRwLockWriteGuard::try_map(self.0.clone().write_owned().await, Option::as_mut).ok()
    }
}

/// File operations can block indefinitely. Hold the table lock only long enough
/// to look up a descriptor, then serialize I/O on that descriptor alone.
#[derive(Debug, Default)]
pub struct FileHandleManager {
    handles: HandleManager<i64, Arc<RwLock<Option<FileHandle>>>>,
}

impl FileHandleManager {
    /// Registers a file under its descriptor.
    ///
    /// If `fd` is currently registered, waits for active operations on the existing
    /// entry to finish without holding the table lock before replacing it.
    ///
    /// # Errors
    /// Returns an error if the handle cannot be inserted.
    pub async fn insert(&self, fd: i64, handle: FileHandle) -> Result<()> {
        loop {
            let mut table = self.handles.write().await;
            let Some(existing) = table.get(&fd).cloned() else {
                table.insert(fd, Arc::new(RwLock::new(Some(handle))));
                return Ok(());
            };
            drop(table);
            let mut slot = existing.write().await;
            let mut table = self.handles.write().await;
            if table
                .get(&fd)
                .is_some_and(|current| Arc::ptr_eq(current, &existing))
            {
                let _ = slot.take();
                table.insert(fd, Arc::new(RwLock::new(Some(handle))));
                return Ok(());
            }
        }
    }

    /// Captures the entry currently registered under `fd` without locking it.
    pub async fn entry(&self, fd: &i64) -> Option<FileEntry> {
        Some(FileEntry(self.handles.get(fd).await?.clone()))
    }

    /// Non-blocking synchronous exclusive access for fast-sync regular-file intrinsics.
    ///
    /// Releases the table lock immediately after cloning the per-descriptor `Arc`, then acquires
    /// `entry.try_write()`. Returns `None` on any lock contention so the caller falls back to the
    /// async path, `Some(None)` if `fd` is not registered or already closed, or `Some(Some(r))`
    /// after running `f` exclusively on the handle.
    pub fn try_with_sync<R>(
        &self,
        fd: &i64,
        f: impl FnOnce(&FileHandle) -> R,
    ) -> Option<Option<R>> {
        let entry_opt = self.handles.try_with_sync(fd, Arc::clone)?;
        let Some(entry) = entry_opt else {
            return Some(None);
        };
        let guard = entry.try_write().ok()?;
        let Some(handle) = guard.as_ref() else {
            return Some(None);
        };
        Some(Some(f(handle)))
    }

    /// Borrows a file for a shared operation.
    pub async fn get(
        &self,
        fd: &i64,
    ) -> Option<OwnedRwLockReadGuard<Option<FileHandle>, FileHandle>> {
        let entry = self.handles.get(fd).await?.clone();
        OwnedRwLockReadGuard::try_map(entry.read_owned().await, Option::as_ref).ok()
    }

    /// Borrows a file for an exclusive operation, such as changing its cursor.
    pub async fn get_mut(
        &self,
        fd: &i64,
    ) -> Option<OwnedRwLockMappedWriteGuard<Option<FileHandle>, FileHandle>> {
        let entry = self.handles.get(fd).await?.clone();
        OwnedRwLockWriteGuard::try_map(entry.write_owned().await, Option::as_mut).ok()
    }

    /// Unregisters a file and waits for its active operations to finish. A
    /// lookup racing with removal sees None if it acquires the lock after close.
    pub async fn remove(&self, fd: &i64) -> Option<FileHandle> {
        let entry = self.handles.remove(fd).await?;
        entry.write().await.take()
    }

    /// Returns whether the descriptor table is empty.
    pub async fn is_empty(&self) -> bool {
        self.handles.read().await.is_empty()
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use tokio::fs::File;

    #[tokio::test]
    async fn test_close_waits_for_its_file_without_locking_the_table() -> Result<()> {
        let files = FileHandleManager::default();
        for fd in [3, 4] {
            files
                .insert(fd, (File::from_std(tempfile::tempfile()?), false).into())
                .await?;
        }
        let active = files.get_mut(&3).await.unwrap();
        let mut close = std::pin::pin!(files.remove(&3));
        tokio::select! {
            biased;
            _ = &mut close => panic!("close did not wait for active I/O"),
            () = tokio::task::yield_now() => {}
        }
        assert!(files.get(&3).await.is_none());
        assert!(files.get_mut(&4).await.is_some());
        drop(active);
        assert!(close.await.is_some());
        assert!(files.remove(&3).await.is_none());

        // Exercise `entry()`, `FileEntry::write()`, and `insert()` replacing an active descriptor.
        let entry = files.entry(&4).await.expect("entry 4");
        let guard = entry.write().await.expect("write entry 4");
        let mut replace =
            std::pin::pin!(files.insert(4, (File::from_std(tempfile::tempfile()?), true).into()));
        tokio::select! {
            biased;
            _ = &mut replace => panic!("insert replaced active fd while locked"),
            () = tokio::task::yield_now() => {}
        }
        drop(guard);
        replace.await?;
        // Previous entry is now closed/empty.
        assert!(entry.write().await.is_none());
        assert!(!files.is_empty().await);
        Ok(())
    }
}
