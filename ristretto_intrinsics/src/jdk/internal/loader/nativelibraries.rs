use ristretto_classfile::VersionSpecification::{Equal, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_17, JAVA_21};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/loader/NativeLibraries.findEntry0(Ljdk/internal/loader/NativeLibraries$NativeLibraryImpl;Ljava/lang/String;)J",
    Equal(JAVA_17)
)]
pub fn find_entry_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name = parameters.pop()?.as_string()?;
    let native_library = parameters.pop()?;
    let handle = native_library.as_object_ref()?.value("handle")?.as_i64()?;
    let vm = thread.vm()?;
    let address = crate::native_library::libraries(vm.as_ref())?
        .find(handle, &name)
        .unwrap_or_default();
    Ok(Some(Value::Long(address)))
}

#[intrinsic_method(
    "jdk/internal/loader/NativeLibraries.findBuiltinLib(Ljava/lang/String;)Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn find_builtin_lib<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let library_file_name = parameters.pop()?.as_string()?;
    let is_intrinsic = crate::native_library::is_intrinsic_native_library(&library_file_name);
    let is_static =
        !is_intrinsic && crate::native_library::has_static_jni_onload(&library_file_name);
    if !is_intrinsic && !is_static {
        return Ok(Some(Value::Object(None)));
    }
    if is_static {
        let library_name = library_file_name.to_object(&thread).await?;
        return Ok(Some(library_name));
    }
    let vm = thread.vm()?;
    let library_path = vm
        .java_home()
        .join("lib")
        .join(library_file_name)
        .to_string_lossy()
        .to_string();
    let library_name = library_path.to_object(&thread).await?;
    Ok(Some(library_name))
}

#[intrinsic_method(
    "jdk/internal/loader/NativeLibraries.load(Ljdk/internal/loader/NativeLibraries$NativeLibraryImpl;Ljava/lang/String;ZZZ)Z",
    Equal(JAVA_17)
)]
pub fn load_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throw_exception_if_fail = parameters.pop_bool()?;
    let is_jni = parameters.pop_bool()?;
    load_native_library(thread.as_ref(), parameters, is_jni, throw_exception_if_fail)
}

#[intrinsic_method(
    "jdk/internal/loader/NativeLibraries.load(Ljdk/internal/loader/NativeLibraries$NativeLibraryImpl;Ljava/lang/String;ZZ)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn load_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throw_exception_if_fail = parameters.pop_bool()?;
    load_native_library(thread.as_ref(), parameters, true, throw_exception_if_fail)
}

pub(crate) fn load_native_library<T: Thread + 'static>(
    thread: &T,
    mut parameters: Parameters,
    is_jni: bool,
    throw_exception_if_fail: bool,
) -> Result<Option<Value>> {
    let is_builtin = parameters.pop_bool()?;
    let name = parameters.pop()?.as_string()?;
    let native_library_value = parameters.pop()?;
    let intrinsic = is_builtin && crate::native_library::is_intrinsic_native_library(name.as_str());
    let is_static = is_builtin && !intrinsic;
    let loader_id = crate::native_library::extract_loader_id(&native_library_value);
    let vm = thread.vm()?;
    if !intrinsic {
        crate::sandbox::check_native_library(vm.as_ref(), &name)?;
    }
    let libs = crate::native_library::libraries(vm.as_ref())?;
    let mut load_result = None;
    let tid = thread.id();
    thread.detach_gc_scope(&mut || {
        load_result =
            Some(libs.load_for_loader(&name, intrinsic, is_static, is_jni, loader_id, Some(tid)));
    });
    let (handle, jni_version) = match load_result.ok_or_else(|| {
        ristretto_types::Error::InternalError("detach_gc_scope did not execute".into())
    })? {
        Ok(loaded) => loaded,
        Err(
            crate::native_library::NativeLoadError::OnLoad(error)
            | crate::native_library::NativeLoadError::Conflict(error),
        ) => {
            return Err(error);
        }
        Err(crate::native_library::NativeLoadError::Open(error)) => {
            if throw_exception_if_fail || matches!(error, ristretto_types::Error::Throwable(_)) {
                return Err(error);
            }
            return Ok(Some(Value::Int(0)));
        }
    };
    let mut native_library = native_library_value.as_object_mut()?;
    native_library.set_value("handle", Value::Long(handle))?;
    native_library.set_value("jniVersion", Value::Int(i32::from(jni_version)))?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "jdk/internal/loader/NativeLibraries.unload(Ljava/lang/String;ZZJ)V",
    Equal(JAVA_17)
)]
pub fn unload_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let _is_builtin = parameters.pop_bool()?;
    let _is_jni = parameters.pop_bool()?;
    let _name = parameters.pop()?.as_string()?;
    let vm = thread.vm()?;
    let libs = crate::native_library::libraries(vm.as_ref())?;
    let tid = thread.id();
    thread.detach_gc_scope(&mut || {
        libs.unload_for_thread(handle, Some(tid));
    });
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/loader/NativeLibraries.unload(Ljava/lang/String;ZJ)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn unload_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?;
    let _is_builtin = parameters.pop_bool()?;
    let _name = parameters.pop()?.as_string()?;
    let vm = thread.vm()?;
    let libs = crate::native_library::libraries(vm.as_ref())?;
    let tid = thread.id();
    thread.detach_gc_scope(&mut || {
        libs.unload_for_thread(handle, Some(tid));
    });
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_library::JniVersion;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_find_entry_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let class = thread
            .class("jdk.internal.loader.NativeLibraries$NativeLibraryImpl")
            .await?;
        let native_library = ristretto_classloader::Object::new(class)?;
        let native_library =
            Value::new_object(vm.garbage_collector(), Reference::Object(native_library));
        let name = "missing".to_object(&thread).await?;
        let result = find_entry_0(thread, Parameters::new(vec![native_library, name]))?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_0() -> Result<()> {
        let (vm, thread) = crate::test::java17_thread().await?;
        let class = thread
            .class("jdk.internal.loader.NativeLibraries$NativeLibraryImpl")
            .await?;
        let native_library = ristretto_classloader::Object::new(class)?;
        let native_library =
            Value::new_object(vm.garbage_collector(), Reference::Object(native_library));
        let name = "sctp".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            native_library.clone(),
            name,
            Value::Int(1),
            Value::Int(1),
            Value::Int(1),
        ]);
        let result = load_0(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(1)));
        let native_library = native_library.as_object_ref()?;
        assert_eq!(
            native_library.value("jniVersion")?,
            Value::Int(i32::from(JniVersion::V1_6))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_load_1() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let class = thread
            .class("jdk.internal.loader.NativeLibraries$NativeLibraryImpl")
            .await?;
        let native_library = ristretto_classloader::Object::new(class)?;
        let native_library =
            Value::new_object(vm.garbage_collector(), Reference::Object(native_library));
        let name = "sctp".to_object(&thread).await?;
        let parameters = Parameters::new(vec![
            native_library.clone(),
            name,
            Value::Int(1),
            Value::Int(1),
        ]);
        let result = load_1(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(1)));
        let native_library = native_library.as_object_ref()?;
        assert_eq!(
            native_library.value("jniVersion")?,
            Value::Int(i32::from(JniVersion::V1_6))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_unload_0() -> Result<()> {
        let (_vm, thread) = crate::test::java17_thread().await?;
        let name = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![name, Value::Int(1), Value::Int(1), Value::Long(2)]);
        let result = unload_0(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_unload_1() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let name = "foo".to_object(&thread).await?;
        let parameters = Parameters::new(vec![name, Value::Int(1), Value::Long(2)]);
        let result = unload_1(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_load_missing_library_throw_and_no_throw() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let unknown = "nonexistent_ristretto_builtin_xyz"
            .to_object(&thread)
            .await?;
        assert_eq!(
            find_builtin_lib(thread.clone(), Parameters::new(vec![unknown])).await?,
            Some(Value::Object(None))
        );

        let class = thread
            .class("jdk.internal.loader.NativeLibraries$NativeLibraryImpl")
            .await?;
        let lib = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(ristretto_classloader::Object::new(class)?),
        );
        let missing = "/nonexistent/ristretto_missing.so"
            .to_object(&thread)
            .await?;
        // throw_exception_if_fail = false => returns 0
        let res_false = load_1(
            thread.clone(),
            Parameters::new(vec![
                lib.clone(),
                missing.clone(),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(res_false, Some(Value::Int(0)));
        // throw_exception_if_fail = true => returns Err
        let res_true = load_1(
            thread,
            Parameters::new(vec![lib, missing, Value::Int(0), Value::Int(1)]),
        );
        assert!(res_true.is_err());
        Ok(())
    }
}
