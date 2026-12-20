use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{Win32WidgetKind, create_top_level_peer, peer_hwnd};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, WindowKind};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WEmbeddedFramePeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let _ = create_top_level_peer(
        vm.as_ref(),
        &this,
        &parent,
        Win32WidgetKind::Frame,
        WindowKind::Embedded,
        false,
        false,
    )?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WEmbeddedFramePeer.getBoundsPrivate()Ljava/awt/Rectangle;",
    Any
)]
pub async fn get_bounds_private<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = peer_hwnd(&this);
    let (x, y, w, h) = if hwnd != 0
        && let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(geom) = state.window_geometry(vm.as_ref(), hwnd)
    {
        (
            geom.x,
            geom.y,
            geom.width.cast_signed(),
            geom.height.cast_signed(),
        )
    } else {
        (0, 0, 0, 0)
    };
    let rect = thread
        .object(
            "java/awt/Rectangle",
            "IIII",
            &[Value::Int(x), Value::Int(y), Value::Int(w), Value::Int(h)],
        )
        .await?;
    Ok(Some(rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wembeddedframepeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert!(
            get_bounds_private(thread, Parameters::default())
                .await?
                .is_some()
        );
        Ok(())
    }
}
