use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_17;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::Equal;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

async fn display_string_impl<T: Thread + 'static>(thread: Arc<T>) -> Result<Option<Value>> {
    let display = ":0".to_object(&thread).await?;
    Ok(Some(display))
}

fn num_screens_impl<T: Thread + 'static>(thread: &Arc<T>) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let count = AwtDisplayState::backend(vm.as_ref()).map_or(1, |b| b.screens().len().max(1));
    Ok(Some(Value::Int(i32::try_from(count).unwrap_or(1))))
}

async fn xinerama_center_point_impl<T: Thread + 'static>(thread: Arc<T>) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let screen = AwtDisplayState::primary_screen(vm.as_ref());
    let cx = screen.x + screen.width.cast_signed() / 2;
    let cy = screen.y + screen.height.cast_signed() / 2;
    let point = thread
        .object("java/awt/Point", "II", &[Value::Int(cx), Value::Int(cy)])
        .await?;
    Ok(Some(point))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.checkShmExt()I",
    LessThanOrEqual(JAVA_8)
)]
pub fn check_shm_ext<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(-1)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getDefaultScreenNum()I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_default_screen_num<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getDisplayString()Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_display_string<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    display_string_impl(thread).await
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getNumScreens()I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_num_screens<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    num_screens_impl(&thread)
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getXineramaCenterPoint()Ljava/awt/Point;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_xinerama_center_point<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    xinerama_center_point_impl(thread).await
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.initDisplay(Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_display<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _glx_requested = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11GraphicsEnvironment.initGLX()Z", LessThanOrEqual(JAVA_8))]
pub fn init_glx<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.initXRender(ZZ)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_x_render<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ignore_linux_version = parameters.pop_bool()?;
    let _verbose = parameters.pop_bool()?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.pRunningXinerama()Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn p_running_xinerama<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.initNativeData()V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn init_native_data<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.checkShmExt()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn check_shm_ext_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(-1)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getDefaultScreenNum()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_default_screen_num_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getDisplayString()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_display_string_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    display_string_impl(thread).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getNumScreens()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_num_screens_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    num_screens_impl(&thread)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.getXineramaCenterPoint()Ljava/awt/Point;",
    Equal(JAVA_11)
)]
pub async fn get_xinerama_center_point_linux_v11<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    xinerama_center_point_impl(thread).await
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.initDisplay(Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_display_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _glx_requested = parameters.pop_bool()?;
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(None)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.initGLX()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_glx_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.initXRender(ZZ)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn init_xrender_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ignore_linux_version = parameters.pop_bool()?;
    let _verbose = parameters.pop_bool()?;
    Ok(Some(Value::from(false)))
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/awt/X11GraphicsEnvironment.pRunningXinerama()Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn p_running_xinerama_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_x11_ge_basic() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(
            get_default_screen_num(thread.clone(), Parameters::default())?,
            Some(Value::Int(0))
        );
        assert_eq!(
            get_num_screens(thread.clone(), Parameters::default())?,
            Some(Value::Int(1))
        );
        assert_eq!(
            init_glx(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        assert_eq!(
            get_display_string(thread, Parameters::default())
                .await?
                .expect("display")
                .as_string()?,
            ":0"
        );
        Ok(())
    }
}
