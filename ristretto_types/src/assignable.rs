use crate::Result;
use crate::Thread;
use ristretto_classfile::JavaStr;
use ristretto_classloader::Class;
use std::sync::Arc;

/// Trait for checking type assignability between Java classes.
pub trait Assignable<T: Thread> {
    /// Returns true if the value can be assigned to the given type.
    ///
    /// # Errors
    /// Returns an error if the assignability check fails.
    fn is_assignable_from<'a>(
        &'a self,
        thread: &'a T,
        other: &'a Arc<Class>,
    ) -> crate::BoxFuture<'a, Result<bool>>;
}

/// Synchronous assignability fast path that handles all linked class, interface, and
/// base-resolved array checks without allocating `BoxFuture`s or cloning `Arc<Class>` per level.
///
/// Returns `None` only when a multi-rank reference array lacks a linked `array_base_class()`
/// (requiring async class resolution via [`Assignable::is_assignable_from`]) or a lock error occurs.
#[must_use]
pub fn is_assignable_from_sync(target: &Arc<Class>, other: &Arc<Class>) -> Option<bool> {
    if Arc::ptr_eq(target, other) {
        return Some(true);
    }

    if target.is_primitive() || other.is_primitive() {
        return Some(
            target.is_primitive() && other.is_primitive() && target.name() == other.name(),
        );
    }

    let target_name = target.name();
    if target_name == "java/lang/Object" {
        return Some(true);
    }

    if target.is_array() {
        if !other.is_array() {
            return Some(false);
        }
        let target_dims = target.array_dimensions();
        let other_dims = other.array_dimensions();
        if target_dims == other_dims {
            let other_name = other.name();
            let target_is_primitive = !target_name.ends_with(';');
            let other_is_primitive = !other_name.ends_with(';');
            if target_is_primitive && other_is_primitive {
                return Some(target_name == other_name);
            }
            if target_is_primitive != other_is_primitive {
                return Some(false);
            }
            if let (Some(t_base), Some(o_base)) =
                (target.array_base_class(), other.array_base_class())
                && t_base.is_linked()
                && o_base.is_linked()
            {
                return is_assignable_from_sync(t_base, o_base);
            }
            return None;
        }
        if target_dims < other_dims {
            return Some(matches!(
                target.array_base_element_type(),
                "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
            ));
        }
        return Some(false);
    }

    if !target.is_interface() && target.is_linked() {
        let mut current = other.parent().ok()?;
        while let Some(cls) = current {
            if Arc::ptr_eq(target, &cls) {
                return Some(true);
            }
            current = cls.parent().ok()?;
        }
        return Some(false);
    }

    implements_interface_sync(target, other)
}

fn implements_interface_sync(target: &Arc<Class>, other: &Arc<Class>) -> Option<bool> {
    if Arc::ptr_eq(target, other) {
        return Some(true);
    }
    if let Some(parent) = other.parent().ok()?
        && implements_interface_sync(target, &parent)?
    {
        return Some(true);
    }
    for interface in other.interfaces().ok()? {
        if implements_interface_sync(target, &interface)? {
            return Some(true);
        }
    }
    Some(false)
}

impl<T: Thread + 'static> Assignable<T> for Arc<Class> {
    fn is_assignable_from<'a>(
        &'a self,
        thread: &'a T,
        other: &'a Arc<Class>,
    ) -> crate::BoxFuture<'a, Result<bool>> {
        if let Some(result) = is_assignable_from_sync(self, other) {
            return Box::pin(std::future::ready(Ok(result)));
        }
        let this = self.clone();
        let other = other.clone();
        Box::pin(async move {
            if Self::ptr_eq(&this, &other) {
                return Ok(true);
            }

            if this.is_primitive() || other.is_primitive() {
                return Ok(this.is_primitive()
                    && other.is_primitive()
                    && this.name() == other.name());
            }

            let self_name = this.name();
            if self_name == "java/lang/Object" {
                return Ok(true);
            }

            // Handle array types
            if other.is_array() && this.is_array() {
                let self_dimensions = this.array_dimensions();
                let other_dimensions = other.array_dimensions();

                if self_dimensions == other_dimensions {
                    let other_name = other.name();
                    let self_is_primitive = !self_name.ends_with(';');
                    let other_is_primitive = !other_name.ends_with(';');

                    if self_is_primitive && other_is_primitive {
                        return Ok(self_name == other_name);
                    }

                    if self_is_primitive != other_is_primitive {
                        return Ok(false);
                    }

                    // Equal ranks reduce to the reference base types. Keep the resolved
                    // definitions for hidden classes and classes from different loaders.
                    let target = reference_base(thread, &this).await?;
                    let source = reference_base(thread, &other).await?;
                    return target.is_assignable_from(thread, &source).await;
                } else if self_dimensions < other_dimensions {
                    // At the target's innermost dimension the source component is still an array.
                    return Ok(matches!(
                        this.array_base_element_type(),
                        "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                    ));
                }

                return Ok(false);
            }

            // Check inheritance hierarchy
            if let Some(parent) = other.parent()?
                && this.is_assignable_from(thread, &parent).await?
            {
                return Ok(true);
            }

            // Check interfaces
            for interface in other.interfaces()? {
                if this.is_assignable_from(thread, &interface).await? {
                    return Ok(true);
                }
            }

            Ok(false)
        })
    }
}

async fn reference_base<T: Thread + 'static>(thread: &T, array: &Arc<Class>) -> Result<Arc<Class>> {
    if let Some(base) = array.array_base_class() {
        return thread.resolve_class(base, false).await;
    }
    thread
        .load_referenced_class(
            array,
            &JavaStr::cow_from_str(array.array_base_element_type()),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils;
    use ristretto_classfile::JAVA_17;

    #[tokio::test]
    async fn test_assignable_identity_object_arrays_parents_and_interfaces() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let thread = test_utils::MockThread::new(vm);

        let object = thread.class("java/lang/Object").await?;
        let string = thread.class("java/lang/String").await?;
        assert!(string.is_assignable_from(&*thread, &string).await?);
        assert!(object.is_assignable_from(&*thread, &string).await?);

        let int_array = test_utils::class("[I", &[])?;
        let other_int_array = test_utils::class("[I", &[])?;
        let long_array = test_utils::class("[J", &[])?;
        assert!(
            int_array
                .is_assignable_from(&*thread, &other_int_array)
                .await?
        );
        assert!(!int_array.is_assignable_from(&*thread, &long_array).await?);

        let string_array = test_utils::class("[Ljava/lang/String;", &[])?;
        let object_array = test_utils::class("[Ljava/lang/Object;", &[])?;
        assert!(
            object_array
                .is_assignable_from(&*thread, &string_array)
                .await?
        );
        assert!(
            !int_array
                .is_assignable_from(&*thread, &string_array)
                .await?
        );

        let two_dimensional_string_array = test_utils::class("[[Ljava/lang/String;", &[])?;
        assert!(
            object_array
                .is_assignable_from(&*thread, &two_dimensional_string_array)
                .await?
        );
        assert!(
            !string_array
                .is_assignable_from(&*thread, &two_dimensional_string_array)
                .await?
        );

        let parent = test_utils::class("example/Parent", &[])?;
        let child = test_utils::class("example/Child", &[])?;
        child.set_parent(Some(parent.clone()))?;
        assert!(parent.is_assignable_from(&*thread, &child).await?);

        let interface = test_utils::class("example/Interface", &[])?;
        let implementation = test_utils::class("example/Implementation", &[])?;
        implementation.set_interfaces(vec![interface.clone()])?;
        assert!(
            interface
                .is_assignable_from(&*thread, &implementation)
                .await?
        );
        let unrelated_interface = test_utils::class("example/UnrelatedInterface", &[])?;
        let unrelated_implementation = test_utils::class("example/UnrelatedImplementation", &[])?;
        unrelated_implementation.set_interfaces(vec![unrelated_interface])?;
        assert!(
            !interface
                .is_assignable_from(&*thread, &unrelated_implementation)
                .await?
        );
        assert!(
            !implementation
                .is_assignable_from(&*thread, &interface)
                .await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_assignable_primitives() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let thread = test_utils::MockThread::new(vm);

        let object = thread.class("java/lang/Object").await?;
        let int_cls = test_utils::class("int", &[])?;
        let other_int_cls = test_utils::class("int", &[])?;
        let long_cls = test_utils::class("long", &[])?;
        let boolean_cls = test_utils::class("boolean", &[])?;
        let void_cls = test_utils::class("void", &[])?;
        let int_array = test_utils::class("[I", &[])?;

        // Primitive types have no supertype and are assignable only to themselves (JLS §5.1.2).
        assert_eq!(is_assignable_from_sync(&object, &int_cls), Some(false));
        assert!(!object.is_assignable_from(&*thread, &int_cls).await?);

        assert_eq!(is_assignable_from_sync(&object, &void_cls), Some(false));
        assert!(!object.is_assignable_from(&*thread, &void_cls).await?);

        assert_eq!(is_assignable_from_sync(&object, &boolean_cls), Some(false));
        assert!(!object.is_assignable_from(&*thread, &boolean_cls).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &object), Some(false));
        assert!(!int_cls.is_assignable_from(&*thread, &object).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &int_cls), Some(true));
        assert!(int_cls.is_assignable_from(&*thread, &int_cls).await?);

        assert_eq!(
            is_assignable_from_sync(&int_cls, &other_int_cls),
            Some(true)
        );
        assert!(int_cls.is_assignable_from(&*thread, &other_int_cls).await?);

        assert_eq!(is_assignable_from_sync(&void_cls, &void_cls), Some(true));
        assert!(void_cls.is_assignable_from(&*thread, &void_cls).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &long_cls), Some(false));
        assert!(!int_cls.is_assignable_from(&*thread, &long_cls).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &int_array), Some(false));
        assert!(!int_cls.is_assignable_from(&*thread, &int_array).await?);

        assert_eq!(is_assignable_from_sync(&int_array, &int_cls), Some(false));
        assert!(!int_array.is_assignable_from(&*thread, &int_cls).await?);

        // Primitive arrays are reference types and subtypes of java/lang/Object.
        assert_eq!(is_assignable_from_sync(&object, &int_array), Some(true));
        assert!(object.is_assignable_from(&*thread, &int_array).await?);

        Ok(())
    }
}
