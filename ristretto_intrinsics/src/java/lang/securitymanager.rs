use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classfile::{JAVA_8, JAVA_21};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Frame, JavaError, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/SecurityManager.classDepth(Ljava/lang/String;)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn class_depth<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _name = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.SecurityManager.classDepth(Ljava/lang/String;)I".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/SecurityManager.classLoaderDepth0()I",
    LessThanOrEqual(JAVA_8)
)]
pub fn class_loader_depth_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.SecurityManager.classLoaderDepth0()I".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/SecurityManager.currentClassLoader0()Ljava/lang/ClassLoader;",
    LessThanOrEqual(JAVA_8)
)]
pub fn current_class_loader_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.SecurityManager.currentClassLoader0()Ljava/lang/ClassLoader;".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/SecurityManager.currentLoadedClass0()Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub fn current_loaded_class_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(JavaError::UnsatisfiedLinkError(
        "java.lang.SecurityManager.currentLoadedClass0()Ljava/lang/Class;".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "java/lang/SecurityManager.getClassContext()[Ljava/lang/Class;",
    LessThanOrEqual(JAVA_21)
)]
pub async fn get_class_context<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = thread.frames().await?;
    let mut classes = Vec::with_capacity(frames.len());
    for frame in frames.iter().rev() {
        let class = frame.class();
        let class_name = class.name();
        if (class_name == "java/lang/SecurityManager" && frame.method().name() == "getClassContext")
            || class_name.starts_with("jdk/internal/reflect/")
            || class_name.starts_with("sun/reflect/")
        {
            continue;
        }
        let class_object = class.to_object(&thread).await?;
        classes.push(class_object);
    }
    let class_array_class = thread.class("[Ljava/lang/Class;").await?;
    let vm = thread.vm()?;
    let reference = Reference::try_from((class_array_class, classes))?;
    let value = Value::try_new_object_async(vm.garbage_collector(), reference).await?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_class_depth() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = class_depth(thread, Parameters::new(vec![Value::Object(None)]));
        assert_eq!(
            "java.lang.SecurityManager.classDepth(Ljava/lang/String;)I",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_class_loader_depth_0() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = class_loader_depth_0(thread, Parameters::default());
        assert_eq!(
            "java.lang.SecurityManager.classLoaderDepth0()I",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_current_class_loader_0() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = current_class_loader_0(thread, Parameters::default());
        assert_eq!(
            "java.lang.SecurityManager.currentClassLoader0()Ljava/lang/ClassLoader;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_current_loaded_class_0() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = current_loaded_class_0(thread, Parameters::default());
        assert_eq!(
            "java.lang.SecurityManager.currentLoadedClass0()Ljava/lang/Class;",
            result.unwrap_err().to_string()
        );
    }

    #[tokio::test]
    async fn test_get_class_context() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await?;
        let result = get_class_context(thread, Parameters::default()).await?;
        let array = result.expect("class array");
        let guard = array.as_reference()?;
        let (_class, elements) = guard.as_class_vec_ref()?;
        assert_eq!(elements, [] as [Value; 0]);
        Ok(())
    }
}
