use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/loader/RawNativeLibraries.load0(Ljdk/internal/loader/RawNativeLibraries$RawNativeLibraryImpl;Ljava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn load_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_value = parameters.pop()?;
    let lib_value = parameters.pop()?;
    if name_value.is_null() || lib_value.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let name = name_value.as_string()?;
    let vm = thread.vm()?;
    crate::sandbox::check_native_library(vm.as_ref(), &name)?;
    let Ok(handle) = crate::native_library::libraries(vm.as_ref())?.load_raw(&name) else {
        return Ok(Some(Value::from(false)));
    };
    let mut lib = lib_value.as_object_mut()?;
    lib.set_value("handle", Value::Long(handle))?;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "jdk/internal/loader/RawNativeLibraries.unload0(Ljava/lang/String;J)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn unload_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let _name = parameters.pop_reference()?;
    if address != 0 {
        let vm = thread.vm()?;
        crate::native_library::libraries(vm.as_ref())?.unload(address);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::{JavaObject, VM};

    #[tokio::test]
    async fn test_load_0_null_or_missing_returns_false() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let result = load_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::from(false)));

        let class = thread
            .class("jdk.internal.loader.RawNativeLibraries$RawNativeLibraryImpl")
            .await?;
        let raw_lib = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(ristretto_classloader::Object::new(class)?),
        );
        let missing = "/nonexistent/ristretto_missing_raw_lib.so"
            .to_object(&thread)
            .await?;
        let result = load_0(thread, Parameters::new(vec![raw_lib, missing]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_unload_0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = unload_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )?;
        assert_eq!(result, None);
        let result_nonzero = unload_0(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(999_999)]),
        )?;
        assert_eq!(result_nonzero, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_load_0_valid_system_library_and_unload() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let class = thread
            .class("jdk.internal.loader.RawNativeLibraries$RawNativeLibraryImpl")
            .await?;
        let raw_lib = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(ristretto_classloader::Object::new(class)?),
        );
        let lib_name = "libc.so.6".to_object(&thread).await?;
        let loaded = load_0(
            Arc::clone(&thread),
            Parameters::new(vec![raw_lib.clone(), lib_name]),
        )?;
        if loaded == Some(Value::from(true)) {
            let handle = raw_lib.as_object_ref()?.value("handle")?.as_i64()?;
            assert_ne!(handle, 0);
            unload_0(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Long(handle)]),
            )?;
        }
        Ok(())
    }
}
