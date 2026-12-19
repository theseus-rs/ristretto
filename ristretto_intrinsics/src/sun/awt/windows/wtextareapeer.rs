use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, Win32WidgetKind, create_child_peer, paint_widget, peer_hwnd,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WTextAreaPeer.create(Lsun/awt/windows/WComponentPeer;)V",
    Any
)]
pub fn create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let parent = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let hwnd = create_child_peer(vm.as_ref(), &this, &parent, Win32WidgetKind::TextArea)?;
    paint_widget(vm.as_ref(), hwnd);
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WTextAreaPeer.replaceRange(Ljava/lang/String;II)V",
    Any
)]
pub fn replace_range<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let end = parameters.pop_int()?;
    let start = parameters.pop_int()?;
    let text_val = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let replacement = if text_val.is_null() {
        String::new()
    } else {
        text_val.as_string()?
    };
    let hwnd = peer_hwnd(&this);
    if hwnd != 0 {
        let vm = thread.vm()?;
        if let Some(win_state) = Win32AwtState::try_for_vm(vm.as_ref())
            && let Some(w) = win_state.widgets.write().get_mut(&hwnd)
        {
            let chars: Vec<char> = w.label.chars().collect();
            let s = usize::try_from(start.max(0)).unwrap_or(0).min(chars.len());
            let e = usize::try_from(end.max(0))
                .unwrap_or(0)
                .min(chars.len())
                .max(s);
            let mut updated = String::new();
            updated.extend(chars.iter().take(s));
            updated.push_str(&replacement);
            updated.extend(chars.iter().skip(e));
            w.label = updated;
        }
        paint_widget(vm.as_ref(), hwnd);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wtextareapeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            create(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            replace_range(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(0)]),
            )?,
            None
        );
        Ok(())
    }
}
