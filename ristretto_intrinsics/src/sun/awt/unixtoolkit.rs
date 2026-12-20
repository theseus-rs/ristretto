use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn flush_display<T: Thread + 'static>(thread: &Arc<T>) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/UNIXToolkit.check_gtk(I)Z", LessThanOrEqual(JAVA_8))]
pub fn check_gtk<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _version = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/UNIXToolkit.get_gtk_version()I", LessThanOrEqual(JAVA_8))]
pub fn get_gtk_version<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "sun/awt/UNIXToolkit.gtkCheckVersionImpl(III)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn gtk_check_version_impl<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _micro = parameters.pop_int()?;
    let _minor = parameters.pop_int()?;
    let _major = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/UNIXToolkit.load_gtk(IZ)Z", LessThanOrEqual(JAVA_8))]
pub fn load_gtk<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _verbose = parameters.pop_bool()?;
    let _version = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/UNIXToolkit.load_gtk_icon(Ljava/lang/String;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn load_gtk_icon<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _filename = parameters.pop_reference()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/UNIXToolkit.load_stock_icon(ILjava/lang/String;IILjava/lang/String;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn load_stock_icon<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _detail = parameters.pop_reference()?;
    let _text_direction = parameters.pop_int()?;
    let _icon_size = parameters.pop_int()?;
    let _stock_id = parameters.pop_reference()?;
    let _widget_type = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/UNIXToolkit.nativeSync()V", LessThanOrEqual(JAVA_8))]
pub fn native_sync<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    flush_display(&thread)
}

#[intrinsic_method("sun/awt/UNIXToolkit.unload_gtk()Z", LessThanOrEqual(JAVA_8))]
pub fn unload_gtk<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/UNIXToolkit.check_gtk(I)Z", GreaterThanOrEqual(JAVA_11))]
pub fn check_gtk_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _version = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/UNIXToolkit.get_gtk_version()I", GreaterThanOrEqual(JAVA_11))]
pub fn get_gtk_version_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/UNIXToolkit.gtkCheckVersionImpl(III)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn gtk_check_version_impl_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _micro = parameters.pop_int()?;
    let _minor = parameters.pop_int()?;
    let _major = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/UNIXToolkit.load_gtk(IZ)Z", GreaterThanOrEqual(JAVA_11))]
pub fn load_gtk_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _verbose = parameters.pop_bool()?;
    let _version = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/UNIXToolkit.load_gtk_icon(Ljava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn load_gtk_icon_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _filename = parameters.pop_reference()?;
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/UNIXToolkit.load_stock_icon(ILjava/lang/String;IILjava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn load_stock_icon_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _detail = parameters.pop_reference()?;
    let _text_direction = parameters.pop_int()?;
    let _icon_size = parameters.pop_int()?;
    let _stock_id = parameters.pop_reference()?;
    let _widget_type = parameters.pop_int()?;
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/UNIXToolkit.nativeSync()V", GreaterThanOrEqual(JAVA_11))]
pub fn native_sync_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    flush_display(&thread)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method("sun/awt/UNIXToolkit.unload_gtk()Z", GreaterThanOrEqual(JAVA_11))]
pub fn unload_gtk_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_unix_toolkit_methods() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(
            check_gtk(thread.clone(), Parameters::new(vec![Value::Int(3)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            get_gtk_version(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert_eq!(native_sync(thread, Parameters::default())?, None);
        Ok(())
    }
}
