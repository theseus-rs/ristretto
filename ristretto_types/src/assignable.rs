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

/// Synchronous, zero-allocation Java assignability check for already-loaded classes.
///
/// Returns `Ok(Some(bool))` whenever assignability can be decided purely from loaded class
/// metadata (all non-array classes, primitive arrays, rank-mismatched arrays, and reference arrays
/// whose base element classes are already linked). Returns `Ok(None)` only when two equal-rank
/// reference arrays need asynchronous base-element class resolution.
///
/// # Errors
/// Returns an error if reading parent/interface metadata fails.
pub fn is_assignable_from_sync(target: &Class, other: &Class) -> Result<Option<bool>> {
    if let Some(fast) = target.is_assignable_from_linked_non_array(other) {
        return Ok(Some(fast));
    }

    let target_name = target.name();
    if other.is_array() && target.is_array() {
        let target_dimensions = target.array_dimensions();
        let other_dimensions = other.array_dimensions();

        if target_dimensions == other_dimensions {
            let other_name = other.name();
            let target_is_primitive = !target_name.ends_with(';');
            let other_is_primitive = !other_name.ends_with(';');

            if target_is_primitive && other_is_primitive {
                return Ok(Some(target_name == other_name));
            }
            if target_is_primitive != other_is_primitive {
                return Ok(Some(false));
            }

            if let (Some(target_base), Some(other_base)) =
                (target.array_base_class(), other.array_base_class())
                && target_base.is_linked()
                && other_base.is_linked()
            {
                return is_assignable_from_sync(target_base, other_base);
            }
            return Ok(None);
        } else if target_dimensions < other_dimensions {
            return Ok(Some(matches!(
                target.array_base_element_type(),
                "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
            )));
        }

        return Ok(Some(false));
    }

    if target.is_array() {
        return Ok(Some(false));
    }

    if other.is_array() {
        return Ok(Some(matches!(
            target_name,
            "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
        )));
    }

    let other_parent = other.parent()?;
    let other_interfaces = other.interfaces()?;
    let mut incomplete = (other.class_file().super_class != 0 && other_parent.is_none())
        || other_interfaces.len() < other.class_file().interfaces.len();

    if let Some(parent) = other_parent {
        match is_assignable_from_sync(target, &parent)? {
            Some(true) => return Ok(Some(true)),
            Some(false) => {}
            None => incomplete = true,
        }
    }

    for interface in other_interfaces {
        match is_assignable_from_sync(target, &interface)? {
            Some(true) => return Ok(Some(true)),
            Some(false) => {}
            None => incomplete = true,
        }
    }

    if incomplete {
        return Ok(None);
    }
    Ok(Some(false))
}

impl<T: Thread + 'static> Assignable<T> for Arc<Class> {
    fn is_assignable_from<'a>(
        &'a self,
        thread: &'a T,
        other: &'a Arc<Class>,
    ) -> crate::BoxFuture<'a, Result<bool>> {
        match is_assignable_from_sync(self, other) {
            Ok(Some(result)) => return Box::pin(std::future::ready(Ok(result))),
            Err(err) => return Box::pin(std::future::ready(Err(err))),
            Ok(None) => {}
        }
        let this = self.clone();
        let other = other.clone();
        Box::pin(async move {
            if this.is_array() && other.is_array() {
                let target = reference_base(thread, &this).await?;
                let source = reference_base(thread, &other).await?;
                return target.is_assignable_from(thread, &source).await;
            }
            let resolved_this = if this.is_linked() {
                this
            } else {
                thread.resolve_class(&this, false).await?
            };
            let resolved_other = if other.is_linked() {
                other
            } else {
                thread.resolve_class(&other, false).await?
            };
            Ok(is_assignable_from_sync(&resolved_this, &resolved_other)?.unwrap_or(false))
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
        assert_eq!(is_assignable_from_sync(&object, &int_cls)?, Some(false));
        assert!(!object.is_assignable_from(&*thread, &int_cls).await?);

        assert_eq!(is_assignable_from_sync(&object, &void_cls)?, Some(false));
        assert!(!object.is_assignable_from(&*thread, &void_cls).await?);

        assert_eq!(is_assignable_from_sync(&object, &boolean_cls)?, Some(false));
        assert!(!object.is_assignable_from(&*thread, &boolean_cls).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &object)?, Some(false));
        assert!(!int_cls.is_assignable_from(&*thread, &object).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &int_cls)?, Some(true));
        assert!(int_cls.is_assignable_from(&*thread, &int_cls).await?);

        assert_eq!(
            is_assignable_from_sync(&int_cls, &other_int_cls)?,
            Some(true)
        );
        assert!(int_cls.is_assignable_from(&*thread, &other_int_cls).await?);

        assert_eq!(is_assignable_from_sync(&void_cls, &void_cls)?, Some(true));
        assert!(void_cls.is_assignable_from(&*thread, &void_cls).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &long_cls)?, Some(false));
        assert!(!int_cls.is_assignable_from(&*thread, &long_cls).await?);

        assert_eq!(is_assignable_from_sync(&int_cls, &int_array)?, Some(false));
        assert!(!int_cls.is_assignable_from(&*thread, &int_array).await?);

        assert_eq!(is_assignable_from_sync(&int_array, &int_cls)?, Some(false));
        assert!(!int_array.is_assignable_from(&*thread, &int_cls).await?);

        // Primitive arrays are reference types and subtypes of java/lang/Object.
        assert_eq!(is_assignable_from_sync(&object, &int_array)?, Some(true));
        assert!(object.is_assignable_from(&*thread, &int_array).await?);

        Ok(())
    }
}
