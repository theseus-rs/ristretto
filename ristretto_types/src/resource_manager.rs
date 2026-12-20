use crate::Error::InternalError;
use crate::Result;
use ristretto_gc::sync::RwLock;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

fn resource_type_mismatch(_: Arc<dyn Any + Send + Sync>) -> crate::Error {
    InternalError("ResourceManager type mismatch".to_string())
}

/// A type-erased VM resource paired with its matching [`TypeId`].
#[derive(Clone)]
pub struct ResourceEntry {
    type_id: TypeId,
    value: Arc<dyn Any + Send + Sync>,
}

impl ResourceEntry {
    /// Creates a new `ResourceEntry` wrapping `resource`.
    #[must_use]
    pub fn new<T: Any + Send + Sync>(resource: T) -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            value: Arc::new(resource),
        }
    }

    /// Returns the [`TypeId`] of the wrapped resource.
    #[must_use]
    pub fn type_id(&self) -> TypeId {
        self.type_id
    }
}

impl fmt::Debug for ResourceEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceEntry")
            .field("type_id", &self.type_id)
            .finish_non_exhaustive()
    }
}

/// Type erased per VM resource storage.
pub struct ResourceManager {
    resources: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl ResourceManager {
    /// Creates a new empty `ResourceManager`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            resources: RwLock::new(HashMap::new()),
        }
    }

    /// Inserts or replaces a resource of type `T`, returning a shared handle to it.
    pub fn insert<T: Any + Send + Sync>(&self, resource: T) -> Arc<T> {
        let arc = Arc::new(resource);
        self.insert_entry(ResourceEntry {
            type_id: TypeId::of::<T>(),
            value: arc.clone(),
        });
        arc
    }

    /// Inserts or replaces a pre-built [`ResourceEntry`].
    pub fn insert_entry(&self, entry: ResourceEntry) {
        // A resource destructor may call back into this manager. Release the guard first.
        let replaced = self.resources.write().insert(entry.type_id, entry.value);
        drop(replaced);
    }

    /// Returns `true` if a resource of type `T` is currently stored.
    #[must_use]
    pub fn contains<T: Any + Send + Sync>(&self) -> bool {
        let guard = self.resources.read();
        guard.contains_key(&TypeId::of::<T>())
    }

    /// Returns a reference to the resource of type `T` if it has already been initialized.
    #[must_use]
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let type_id = TypeId::of::<T>();
        let guard = self.resources.read();
        let resource = guard.get(&type_id)?;
        resource.clone().downcast::<T>().ok()
    }

    /// Returns a reference to the resource of type `T`, initializing it with `init`
    /// if it does not yet exist.
    ///
    /// # Errors
    ///
    /// Returns an error if a resource was previously stored under the same `TypeId` with a
    /// different concrete type.
    pub fn get_or_init<T: Any + Send + Sync, F: FnOnce() -> T>(&self, init: F) -> Result<Arc<T>> {
        let type_id = TypeId::of::<T>();

        // Fast path: read lock
        {
            let guard = self.resources.read();
            if let Some(resource) = guard.get(&type_id) {
                return resource
                    .clone()
                    .downcast::<T>()
                    .map_err(resource_type_mismatch);
            }
        }

        // Slow path: write lock, double-check
        let mut guard = self.resources.write();
        guard
            .entry(type_id)
            .or_insert_with(|| Arc::new(init()))
            .clone()
            .downcast::<T>()
            .map_err(resource_type_mismatch)
    }
}

impl Default for ResourceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ResourceManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.resources.read();
        f.debug_struct("ResourceManager")
            .field("resource_count", &guard.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portable_atomic::{AtomicI64, Ordering};

    struct TestResource {
        counter: AtomicI64,
    }

    impl TestResource {
        fn new() -> Self {
            Self {
                counter: AtomicI64::new(0),
            }
        }
    }

    fn string_resource() -> String {
        "hello".to_string()
    }

    #[test]
    fn test_new() {
        let manager = ResourceManager::new();
        let debug = format!("{manager:?}");
        assert!(debug.contains("resource_count: 0"));
    }

    #[test]
    fn test_default() {
        let manager = ResourceManager::default();
        let debug = format!("{manager:?}");
        assert!(debug.contains("resource_count: 0"));
    }

    #[test]
    fn test_get_or_init() {
        let manager = ResourceManager::new();
        let resource = manager.get_or_init(TestResource::new).expect("resource");
        assert_eq!(resource.counter.load(Ordering::SeqCst), 0);
        resource.counter.store(42, Ordering::SeqCst);

        // Second call returns the same instance
        let resource2 = manager.get_or_init(TestResource::new).expect("resource");
        assert_eq!(resource2.counter.load(Ordering::SeqCst), 42);
    }

    #[test]
    fn test_different_types() {
        let manager = ResourceManager::new();
        let _r1 = manager.get_or_init(TestResource::new).expect("resource");
        let r2 = manager
            .get_or_init(string_resource as fn() -> String)
            .expect("resource");
        assert_eq!(*r2, "hello");
        let r3 = manager
            .get_or_init(string_resource as fn() -> String)
            .expect("resource");
        assert_eq!(*r3, "hello");

        let debug = format!("{manager:?}");
        assert!(debug.contains("resource_count: 2"));
    }

    #[test]
    fn test_type_mismatch() {
        let manager = ResourceManager::new();
        manager
            .resources
            .write()
            .insert(TypeId::of::<TestResource>(), Arc::new("wrong".to_string()));
        assert!(manager.get_or_init(TestResource::new).is_err());

        let manager = ResourceManager::new();
        manager
            .resources
            .write()
            .insert(TypeId::of::<String>(), Arc::new(TestResource::new()));
        assert!(
            manager
                .get_or_init(string_resource as fn() -> String)
                .is_err()
        );
    }

    #[test]
    fn test_replacement_drops_resource_outside_write_lock() {
        struct Resource {
            manager: std::sync::Weak<ResourceManager>,
            drops: Arc<AtomicI64>,
        }

        impl Drop for Resource {
            fn drop(&mut self) {
                if let Some(manager) = self.manager.upgrade() {
                    // Fail immediately instead of deadlocking if replacement holds the lock.
                    assert!(manager.resources.try_read().is_some());
                    assert!(manager.contains::<Self>());
                    self.drops.fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        let manager = Arc::new(ResourceManager::new());
        let drops = Arc::new(AtomicI64::new(0));
        let resource = || Resource {
            manager: Arc::downgrade(&manager),
            drops: drops.clone(),
        };
        manager.insert(resource());
        manager.insert(resource());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        manager.insert_entry(ResourceEntry::new(resource()));
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn test_insert_and_insert_entry() {
        let manager = ResourceManager::new();
        assert!(!manager.contains::<String>());
        let first = manager.insert("first".to_string());
        assert!(manager.contains::<String>());
        assert_eq!(*first, "first");
        assert_eq!(
            manager.get::<String>().as_deref(),
            Some(&"first".to_string())
        );

        let entry = ResourceEntry::new("second".to_string());
        assert_eq!(entry.type_id(), TypeId::of::<String>());
        assert!(format!("{entry:?}").contains("ResourceEntry"));
        manager.insert_entry(entry);
        assert_eq!(
            manager.get::<String>().as_deref(),
            Some(&"second".to_string())
        );
    }
}
