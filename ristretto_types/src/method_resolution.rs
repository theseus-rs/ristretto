//! Receiver class loading for runtime calls. Hierarchy resolution is provided by `Class`.

use crate::{JavaError, Result, Thread};
use ristretto_classfile::attributes::Attribute;
use ristretto_classloader::{Class, FlatReference, Value};
use std::sync::Arc;

/// Get the run-time class of an object or array receiver.
///
/// # Errors
/// Returns an error for null/non-reference values or if a primitive array class cannot load.
pub async fn receiver_class<T: Thread + ?Sized>(
    thread: &T,
    receiver: &Value,
) -> Result<Arc<Class>> {
    if receiver.is_null() {
        return Err(JavaError::NullPointerException(None).into());
    }
    let name = {
        let reference = receiver.as_reference()?;
        match &*reference {
            FlatReference::Object(object) => return Ok(object.class().clone()),
            FlatReference::Array(array) => return Ok(array.class.clone()),
            _ => reference.class_name()?,
        }
    };
    thread.class(&name).await
}

/// Resolve and validate both nest hosts before allowing private member access.
///
/// # Errors
/// Returns an error if nest metadata cannot be resolved or the host does not list the member.
pub async fn are_nestmates<T: Thread + ?Sized>(
    thread: &T,
    left: &Arc<Class>,
    right: &Arc<Class>,
) -> Result<bool> {
    if Arc::ptr_eq(left, right) {
        return Ok(true);
    }
    if !left.same_runtime_package(right)? {
        return Ok(false);
    }
    Ok(Arc::ptr_eq(
        &nest_host(thread, left).await?,
        &nest_host(thread, right).await?,
    ))
}

/// Resolve a class's dynamically assigned or class-file nest host.
///
/// # Errors
/// Returns an error if a symbolic host cannot be loaded or does not list its member.
pub async fn nest_host<T: Thread + ?Sized>(thread: &T, class: &Arc<Class>) -> Result<Arc<Class>> {
    if let Some(host) = class.dynamic_nest_host() {
        return Ok(host.clone());
    }
    // Hidden classes defined without NESTMATE ignore class-file NestHost attributes (JEP 371).
    if class.is_hidden() {
        return Ok(class.clone());
    }
    for attribute in &class.class_file().attributes {
        if let Attribute::NestHost {
            host_class_index, ..
        } = attribute
        {
            let host_name = class.constant_pool().try_get_class(*host_class_index)?;
            if host_name.as_bytes().starts_with(b"[") {
                return Err(JavaError::IllegalAccessError(
                    ["Invalid nest host for ", class.name()].concat(),
                )
                .into());
            }
            let host = thread.load_referenced_class(class, host_name).await?;
            if class.same_runtime_package(&host)? {
                for attribute in &host.class_file().attributes {
                    if let Attribute::NestMembers { class_indexes, .. } = attribute {
                        for index in class_indexes {
                            if host.constant_pool().try_get_class(*index)? == class.java_name() {
                                return Ok(host);
                            }
                        }
                    }
                }
            }
            return Err(JavaError::IllegalAccessError(
                ["Invalid nest host for ", class.name()].concat(),
            )
            .into());
        }
    }
    Ok(class.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, VM, test_utils};
    use ristretto_classfile::{ClassFile, ConstantPool, JAVA_17};
    use ristretto_classloader::{Object, Reference};

    fn class_with_attributes(
        name: &str,
        configure: impl FnOnce(&mut ConstantPool<'_>) -> Result<Vec<Attribute>>,
    ) -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class(name)?;
        let attributes = configure(&mut constant_pool)?;
        Ok(Class::from(
            None,
            ClassFile {
                constant_pool,
                this_class,
                attributes,
                ..Default::default()
            },
        )?)
    }

    #[tokio::test]
    async fn test_receiver_class_variants() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let thread = test_utils::MockThread::new(vm.clone());
        let gc = vm.garbage_collector();

        // Null receiver throws NullPointerException.
        assert!(matches!(
            receiver_class(&*thread, &Value::Object(None)).await,
            Err(Error::JavaError(JavaError::NullPointerException(_)))
        ));

        // Object receiver returns its exact class.
        let foo_cls = test_utils::class("example/Foo", &[])?;
        let foo_obj = Value::try_from_object(gc, Object::new(foo_cls.clone())?)?;
        assert!(Arc::ptr_eq(
            &receiver_class(&*thread, &foo_obj).await?,
            &foo_cls
        ));

        // Reference array receiver returns its array class.
        let arr_cls = test_utils::class("[Ljava/lang/Object;", &[])?;
        let arr_ref =
            crate::array::allocate_null_reference_array_in_async(gc, arr_cls.clone(), 1).await?;
        let arr_val = Value::try_new_object(gc, arr_ref)?;
        assert!(Arc::ptr_eq(
            &receiver_class(&*thread, &arr_val).await?,
            &arr_cls
        ));

        // Primitive array receiver resolves class via thread.class().
        let int_arr = Value::try_new_object(gc, Reference::IntArray(vec![1, 2]))?;
        assert_eq!(receiver_class(&*thread, &int_arr).await?.name(), "[I");
        Ok(())
    }

    #[tokio::test]
    async fn test_nest_host_and_are_nestmates() -> Result<()> {
        let vm = test_utils::MockVm::new(JAVA_17);
        let thread = test_utils::MockThread::new(vm.clone());

        let host = class_with_attributes("pkg/Host", |cp| {
            let name_index = cp.add_utf8("NestMembers")?;
            let m0 = cp.add_class("pkg/OtherMember")?;
            let m1 = cp.add_class("pkg/Member")?;
            Ok(vec![Attribute::NestMembers {
                name_index,
                class_indexes: vec![m0, m1],
            }])
        })
        .expect("host");
        let member = class_with_attributes("pkg/Member", |cp| {
            let name_index = cp.add_utf8("NestHost")?;
            let host_class_index = cp.add_class("pkg/Host")?;
            Ok(vec![Attribute::NestHost {
                name_index,
                host_class_index,
            }])
        })
        .expect("member");
        let outsider_same_pkg = class_with_attributes("pkg/Outsider", |cp| {
            let name_index = cp.add_utf8("NestHost")?;
            let host_class_index = cp.add_class("pkg/Host")?;
            Ok(vec![Attribute::NestHost {
                name_index,
                host_class_index,
            }])
        })
        .expect("outsider");
        let bad_array_host = class_with_attributes("pkg/BadArrayHost", |cp| {
            let name_index = cp.add_utf8("NestHost")?;
            let host_class_index = cp.add_class("[Lpkg/Host;")?;
            Ok(vec![Attribute::NestHost {
                name_index,
                host_class_index,
            }])
        })
        .expect("bad_array_host");
        let cross_pkg_member = class_with_attributes("other/CrossPkg", |cp| {
            let name_index = cp.add_utf8("NestHost")?;
            let host_class_index = cp.add_class("pkg/Host")?;
            Ok(vec![Attribute::NestHost {
                name_index,
                host_class_index,
            }])
        })
        .expect("cross_pkg");
        let other_pkg = test_utils::class("other/Cls", &[])?;

        thread.register_class(host.clone()).await?;
        thread.register_class(member.clone()).await?;

        assert!(are_nestmates(&*thread, &host, &host).await?);
        assert!(!are_nestmates(&*thread, &host, &other_pkg).await?);
        assert!(are_nestmates(&*thread, &host, &member).await?);
        assert!(Arc::ptr_eq(&nest_host(&*thread, &member).await?, &host));
        assert!(matches!(
            nest_host(&*thread, &cross_pkg_member).await,
            Err(Error::JavaError(JavaError::IllegalAccessError(_)))
        ));

        // Array NestHost attribute is rejected with IllegalAccessError.
        assert!(matches!(
            nest_host(&*thread, &bad_array_host).await,
            Err(Error::JavaError(JavaError::IllegalAccessError(_)))
        ));
        // Host not listing member in NestMembers is rejected with IllegalAccessError.
        assert!(matches!(
            nest_host(&*thread, &outsider_same_pkg).await,
            Err(Error::JavaError(JavaError::IllegalAccessError(_)))
        ));

        // Hidden class without dynamic nest host is its own nest host.
        let hidden_cf = test_utils::class_file("pkg/Hidden", &[], None)?;
        let hidden = Class::from_hidden(None, hidden_cf, 1)?;
        assert!(Arc::ptr_eq(&nest_host(&*thread, &hidden).await?, &hidden));

        // Dynamic nest host takes precedence.
        hidden.set_dynamic_nest_host(host.clone())?;
        assert!(Arc::ptr_eq(&nest_host(&*thread, &hidden).await?, &host));
        Ok(())
    }
}
