use crate::java::lang::class;
use crate::jdk::internal::loader::bootloader::ensure_boot_module_reference;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::attributes::Attribute;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Frame;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/reflect/Reflection.areNestMates(Ljava/lang/Class;Ljava/lang/Class;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn are_nest_mates<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let member_class = parameters.pop()?;
    let current_class = parameters.pop()?;
    if member_class.is_null() || current_class.is_null() {
        return Ok(Some(Value::from(false)));
    }

    let member_class = class::get_class_no_init(&thread, &member_class).await?;
    let current_class = class::get_class_no_init(&thread, &current_class).await?;
    let are_nest_mates =
        ristretto_types::method_resolution::are_nestmates(&*thread, &member_class, &current_class)
            .await
            .unwrap_or(false);
    Ok(Some(Value::from(are_nest_mates)))
}

#[intrinsic_method(
    "jdk/internal/reflect/Reflection.getCallerClass()Ljava/lang/Class;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_caller_class<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = thread.frames().await?;
    // Skip frames:
    // - Frame 0: The current intrinsic (getCallerClass)
    // - Frame 1: The immediate caller (typically Reflection.getCallerClass bytecode frame)
    // - Any additional reflection/method-handle infrastructure frames that shouldn't be visible
    //
    // The key is to find the "real" caller; the first class that is not part of the
    // reflection or method handle implementation machinery.
    //
    // We skip:
    // - jdk/internal/reflect/* (reflection implementation)
    // - sun/reflect/* (legacy reflection)
    //
    // We do NOT skip java/lang/invoke/* because those classes may legitimately call
    // getCallerClass to get their own class (e.g., StringConcatFactory calling
    // MethodHandles.lookup() should get a lookup for StringConcatFactory, not the user class).
    if frames.iter().rev().any(|frame| {
        matches!(frame.class().name(), "java/lang/Class" | "java/lang/Module")
            && matches!(frame.method().name(), "getResourceAsStream" | "getResource")
    }) {
        ensure_boot_module_reference(&thread, "java.base").await?;
    }

    for frame in frames.iter().rev().skip(1) {
        let class = frame.class();
        let class_name = class.name();
        let method_name = frame.method().name();
        // Skip only reflection invocation trampoline frames (not static initializers or helpers
        // such as `DirectMethodHandleAccessor$NativeAccessor$ReflectiveInvoker.<clinit>`).
        if (class_name.starts_with("jdk/internal/reflect/")
            || class_name.starts_with("sun/reflect/"))
            && matches!(
                method_name,
                "invoke"
                    | "invoke0"
                    | "invokeImpl"
                    | "newInstance"
                    | "newInstance0"
                    | "newInstanceImpl"
            )
        {
            continue;
        }
        if is_caller_sensitive_frame(frame.as_ref())? {
            continue;
        }
        let class_object = class.to_object(&thread).await?;
        return Ok(Some(class_object));
    }
    // No caller found
    Ok(Some(Value::Object(None)))
}

fn is_caller_sensitive_frame<F: Frame>(frame: &F) -> Result<bool> {
    let class_file = frame.class().class_file();
    let constant_pool = &class_file.constant_pool;
    let method = frame.method();
    for attribute in &method.definition().attributes {
        let (Attribute::RuntimeVisibleAnnotations { annotations, .. }
        | Attribute::RuntimeInvisibleAnnotations { annotations, .. }) = attribute
        else {
            continue;
        };
        for annotation in annotations {
            let annotation_type = constant_pool.try_get_utf8(annotation.type_index)?;
            if annotation_type == "Ljdk/internal/reflect/CallerSensitive;"
                || annotation_type == "Lsun/reflect/CallerSensitive;"
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[intrinsic_method(
    "jdk/internal/reflect/Reflection.getClassAccessFlags(Ljava/lang/Class;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_class_access_flags<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let class = class::get_class_no_init(&*thread, &object).await?;
    let class_file = class.class_file();
    let access_flags = &class_file.access_flags;
    #[expect(clippy::cast_lossless)]
    let class_access_flags = access_flags.bits() as i32;
    Ok(Some(Value::Int(class_access_flags)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_are_nest_mates_current_class_null_is_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let current_class = Value::Object(None);
        let member_class = thread
            .class("java.lang.String")
            .await?
            .to_object(&thread)
            .await?;
        let mut parameters = Parameters::default();
        parameters.push(current_class);
        parameters.push(member_class);
        let value = are_nest_mates(thread, parameters)
            .await?
            .expect("nest_mates");
        let are_nest_mates = value.as_bool()?;
        assert!(!are_nest_mates);
        Ok(())
    }

    #[tokio::test]
    async fn test_are_nest_mates_member_class_null_is_false() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let current_class = thread
            .class("java.lang.String")
            .await?
            .to_object(&thread)
            .await?;
        let member_class = Value::Object(None);
        let mut parameters = Parameters::default();
        parameters.push(current_class);
        parameters.push(member_class);
        let value = are_nest_mates(thread, parameters)
            .await?
            .expect("nest_mates");
        let are_nest_mates = value.as_bool()?;
        assert!(!are_nest_mates);
        Ok(())
    }

    #[tokio::test]
    async fn test_are_nest_mates_same_class_is_true() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let string_class = thread
            .class("java.lang.String")
            .await?
            .to_object(&thread)
            .await?;
        let current_class = string_class.clone();
        let member_class = string_class;
        let mut parameters = Parameters::default();
        parameters.push(current_class);
        parameters.push(member_class);
        let value = are_nest_mates(thread, parameters)
            .await?
            .expect("nest_mates");
        let are_nest_mates = value.as_bool()?;
        assert!(are_nest_mates);
        Ok(())
    }

    #[tokio::test]
    async fn test_are_nest_mates_same_nest_host_is_true() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let current_class = thread
            .class("java.lang.Integer")
            .await?
            .to_object(&thread)
            .await?;
        let member_class = thread
            .class("java.lang.Integer$IntegerCache")
            .await?
            .to_object(&thread)
            .await?;
        let mut parameters = Parameters::default();
        parameters.push(current_class);
        parameters.push(member_class);
        let value = are_nest_mates(thread, parameters)
            .await?
            .expect("nest_mates");
        let are_nest_mates = value.as_bool()?;
        assert!(are_nest_mates);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_class_access_flags() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let class = thread.class("java.lang.String").await?;
        let class_object = class.to_object(&thread).await?;
        let parameters = Parameters::new(vec![class_object]);
        let result = get_class_access_flags(thread, parameters).await?;
        let access_flags = result.expect("access_flags").as_i32()?;
        assert_eq!(access_flags, 49);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_caller_class_skips_reflection_frame() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let gc = vm.garbage_collector();
        let class_cls = thread
            .class("java/lang/Class")
            .await?
            .to_object(&thread)
            .await?;
        let str_cls = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let class_arr = thread.class("[Ljava/lang/Class;").await?;
        let obj_arr = thread.class("[Ljava/lang/Object;").await?;
        let params = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((class_arr, vec![str_cls]))?,
        );
        let for_name = vm
            .invoke(
                "java.lang.Class",
                "getDeclaredMethod(Ljava/lang/String;[Ljava/lang/Class;)Ljava/lang/reflect/Method;",
                &[class_cls, "forName".to_object(&thread).await?, params],
            )
            .await?
            .expect("forName");
        let target_name = "java.lang.Integer".to_object(&thread).await?;
        let invoke_args = Value::new_object(
            gc,
            ristretto_classloader::Reference::try_from((obj_arr, vec![target_name]))?,
        );
        let result = vm
            .invoke(
                "java.lang.reflect.Method",
                "invoke(Ljava/lang/Object;[Ljava/lang/Object;)Ljava/lang/Object;",
                &[for_name, Value::Object(None), invoke_args],
            )
            .await?;
        assert!(result.is_some());
        Ok(())
    }
}
