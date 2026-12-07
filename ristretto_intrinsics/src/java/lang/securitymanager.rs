use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classfile::{JAVA_8, JAVA_21, JavaStr};
use ristretto_classloader::{Class, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Frame, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

fn is_skipped_reflection_class(class_name: &str) -> bool {
    class_name.starts_with("jdk/internal/reflect/") || class_name.starts_with("sun/reflect/")
}

fn is_security_manager_helper(class_name: &str, method_name: &str) -> bool {
    class_name == "java/lang/SecurityManager"
        && matches!(
            method_name,
            "classDepth"
                | "inClass"
                | "classLoaderDepth"
                | "classLoaderDepth0"
                | "currentClassLoader"
                | "currentClassLoader0"
                | "currentLoadedClass"
                | "currentLoadedClass0"
                | "inClassLoader"
                | "getClassContext"
        )
}

async fn resolve_class_loader<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
) -> Result<Value> {
    if let Some(class_mirror) = class.object()? {
        return Ok(class_mirror.as_object_ref()?.value("classLoader")?);
    }
    if let Some(loader) = class.class_loader()? {
        if loader.name() == "bootstrap" {
            return Ok(Value::Object(None));
        }
        if let Some(loader_obj) = loader.object().await {
            return Ok(loader_obj);
        }
        let class_mirror = class.to_object(thread).await?;
        return Ok(class_mirror.as_object_ref()?.value("classLoader")?);
    }
    Ok(Value::Object(None))
}

/// Returns `true` if `loader` is `null` (bootstrap), `ClassLoader.getSystemClassLoader()`
/// (`ClassLoader.scl`), or an ancestor of the system class loader (e.g. `ExtClassLoader`).
///
/// Per the Java 8 `SecurityManager.currentClassLoader()` specification and `HotSpot`'s
/// `JVM_CurrentClassLoader` / `JVM_CurrentLoadedClass` / `JVM_ClassLoaderDepth`, these
/// built-in loaders are skipped when locating the most recent user-defined class loader frame.
async fn is_system_or_ancestor_loader<T: Thread + 'static>(
    thread: &Arc<T>,
    loader: &Value,
) -> bool {
    let Value::Object(Some(candidate)) = loader else {
        return true;
    };
    let Ok(vm) = thread.vm() else {
        return false;
    };
    let root = vm.class_loader().read().await.clone();
    let Ok(cl_name) = JavaStr::try_from_str("java/lang/ClassLoader") else {
        return false;
    };
    let Some(cl_class) = root.find_loaded(cl_name).await else {
        return false;
    };
    let Ok(mut current) = cl_class.static_value("scl") else {
        return false;
    };
    while let Value::Object(Some(sys_obj)) = &current {
        if sys_obj.ptr_eq(candidate) {
            return true;
        }
        let next = current
            .as_object_ref()
            .ok()
            .and_then(|obj| obj.value("parent").ok())
            .unwrap_or(Value::Object(None));
        current = next;
    }
    false
}

async fn find_current_loaded_frame<T: Thread + 'static>(
    thread: &Arc<T>,
) -> Result<Option<(usize, Arc<Class>, Value)>> {
    let frames = thread.frames().await?;
    let privileged_depth = thread.innermost_privileged_frame_depth();
    let mut depth = 0usize;
    for (idx, frame) in frames.iter().enumerate().rev() {
        let class = frame.class();
        let class_name = class.name();
        let method_name = frame.method().name();
        if is_skipped_reflection_class(class_name)
            || is_security_manager_helper(class_name, method_name)
        {
            continue;
        }
        if class_name == "java/security/AccessController" && method_name.starts_with("doPrivileged")
        {
            break;
        }
        let loader = resolve_class_loader(thread, class).await?;
        if !is_system_or_ancestor_loader(thread, &loader).await {
            return Ok(Some((depth + 1, class.clone(), loader)));
        }
        // Stop after checking the caller frame of a native `doPrivileged` boundary (which sits
        // immediately below `privileged_depth`).
        if let Some(pf_depth) = privileged_depth
            && idx < pf_depth
        {
            break;
        }
        depth += 1;
    }
    Ok(None)
}

#[intrinsic_method(
    "java/lang/SecurityManager.classDepth(Ljava/lang/String;)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn class_depth<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_ref = parameters.pop_reference()?;
    let _this = parameters.pop_reference().ok();
    let Some(name_obj) = name_ref else {
        return Ok(Some(Value::Int(-1)));
    };
    let target_name = Value::Object(Some(name_obj)).as_string()?.replace('.', "/");
    let frames = thread.frames().await?;
    let mut depth = 0usize;
    for frame in frames.iter().rev() {
        let class = frame.class();
        let class_name = class.name();
        if is_skipped_reflection_class(class_name)
            || (class_name == "java/lang/SecurityManager" && frame.method().name() == "classDepth")
        {
            continue;
        }
        if class_name == target_name {
            let depth_i32 = i32::try_from(depth)?;
            return Ok(Some(Value::Int(depth_i32)));
        }
        depth += 1;
    }
    Ok(Some(Value::Int(-1)))
}

#[intrinsic_method(
    "java/lang/SecurityManager.classLoaderDepth0()I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn class_loader_depth_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop_reference().ok();
    let depth = match find_current_loaded_frame(&thread).await? {
        Some((depth, _, _)) => i32::try_from(depth)?,
        None => -1,
    };
    Ok(Some(Value::Int(depth)))
}

#[intrinsic_method(
    "java/lang/SecurityManager.currentClassLoader0()Ljava/lang/ClassLoader;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn current_class_loader_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop_reference().ok();
    let loader = match find_current_loaded_frame(&thread).await? {
        Some((_, _, loader)) => loader,
        None => Value::Object(None),
    };
    Ok(Some(loader))
}

#[intrinsic_method(
    "java/lang/SecurityManager.currentLoadedClass0()Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn current_loaded_class_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop_reference().ok();
    let class_obj = match find_current_loaded_frame(&thread).await? {
        Some((_, class, _)) => class.to_object(&thread).await?,
        None => Value::Object(None),
    };
    Ok(Some(class_obj))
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
            || is_skipped_reflection_class(class_name)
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
    async fn test_class_depth() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let null_result =
            class_depth(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(null_result, Some(Value::Int(-1)));

        let target = "java.lang.String".to_object(&thread).await?;
        let missing = class_depth(thread, Parameters::new(vec![target])).await?;
        assert_eq!(missing, Some(Value::Int(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_class_loader_depth_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = class_loader_depth_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Int(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_current_class_loader_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = current_class_loader_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }

    #[tokio::test]
    async fn test_current_loaded_class_0() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = current_loaded_class_0(thread, Parameters::default()).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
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
