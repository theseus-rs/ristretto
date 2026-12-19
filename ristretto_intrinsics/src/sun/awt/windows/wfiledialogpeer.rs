use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::awt::windows::wobjectpeer::{
    Win32AwtState, target_bool_field, target_int_field, target_string_field,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{FileDialogMode, FileDialogRequest, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WFileDialogPeer._dispose()V", Any)]
pub fn dispose<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFileDialogPeer._hide()V", Any)]
pub fn hide<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFileDialogPeer._show()V", Any)]
pub async fn show<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    if this.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let title = target_string_field(&this, "title");
    let dir = {
        let d = target_string_field(&this, "dir");
        (!d.is_empty()).then_some(d)
    };
    let file = {
        let f = target_string_field(&this, "file");
        (!f.is_empty()).then_some(f)
    };
    let mode_int = target_int_field(&this, "mode", 0);
    let multiple = target_bool_field(&this, "multipleMode", false);
    let mode = if mode_int == 1 {
        FileDialogMode::Save
    } else if multiple {
        FileDialogMode::OpenMultiple
    } else {
        FileDialogMode::Open
    };

    let req = FileDialogRequest {
        mode,
        title,
        directory: dir,
        default_file: file,
        filters: Vec::new(),
        parent: None,
    };

    let selected = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.show_file_dialog(req)?
    } else {
        None
    };

    if let Some(files) = selected
        && !files.is_empty()
    {
        // Grant sandbox path access to all user-picked files.
        if let Some(policy) = vm.sandbox_policy() {
            for f in &files {
                if let Some(p) = &f.path {
                    if mode == FileDialogMode::Save {
                        policy.allow_write_path(p);
                    } else {
                        policy.allow_read_path(p);
                    }
                }
            }
        }
        // Encode into Windows OPENFILENAME buffer expected by WFileDialogPeer.handleSelected(char[]):
        // Single file: full path; Multiple files: dir + '\0' + name1 + '\0' + name2
        let encoded: String = if files.len() == 1
            && let Some(f) = files.first()
        {
            f.path.clone().unwrap_or_else(|| f.name.clone())
        } else {
            let first = files.first().and_then(|f| f.path.as_deref()).unwrap_or("");
            let parent = std::path::Path::new(first)
                .parent()
                .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
            let mut s = parent;
            for f in &files {
                s.push('\0');
                s.push_str(&f.name);
            }
            s
        };
        let utf16: Vec<u16> = encoded.encode_utf16().collect();
        let chars_arr =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(utf16)).await?;
        let _ = thread
            .invoke(
                "sun/awt/windows/WFileDialogPeer",
                "handleSelected([C)V",
                &[this, chars_arr],
            )
            .await;
    } else {
        let _ = thread
            .invoke(
                "sun/awt/windows/WFileDialogPeer",
                "handleCancel()V",
                &[this],
            )
            .await;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WFileDialogPeer.getLocationOnScreen()Ljava/awt/Point;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_location_on_screen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let pt = thread
        .object("java/awt/Point", "II", &[Value::Int(0), Value::Int(0)])
        .await?;
    Ok(Some(pt))
}

#[intrinsic_method("sun/awt/windows/WFileDialogPeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WFileDialogPeer.setFilterString(Ljava/lang/String;)V",
    Any
)]
pub fn set_filter_string<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let filter = parameters.pop()?;
    if !filter.is_null() {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        *win_state.file_dialog_filter.write() = filter.as_string()?;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFileDialogPeer.toBack()V", Any)]
pub fn to_back<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WFileDialogPeer.toFront()V", Any)]
pub fn to_front<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wfiledialogpeer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            set_filter_string(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(show(thread.clone(), Parameters::default()).await?, None);
        assert_eq!(hide(thread.clone(), Parameters::default())?, None);
        assert_eq!(dispose(thread.clone(), Parameters::default())?, None);
        assert_eq!(to_front(thread.clone(), Parameters::default())?, None);
        assert_eq!(to_back(thread.clone(), Parameters::default())?, None);
        assert!(
            get_location_on_screen(thread, Parameters::default())
                .await?
                .is_some()
        );
        Ok(())
    }
}
