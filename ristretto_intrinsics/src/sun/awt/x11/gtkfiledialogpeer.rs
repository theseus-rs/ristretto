use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    FileDialogMode, FileDialogRequest, JavaObject, Parameters, Result, Thread, VM,
};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/GtkFileDialogPeer.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/GtkFileDialogPeer.quit()V", Any)]
pub fn quit<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/GtkFileDialogPeer.run(Ljava/lang/String;ILjava/lang/String;Ljava/lang/String;Ljava/io/FilenameFilter;ZII)V",
    Any
)]
pub async fn run<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let multiple = parameters.pop_bool()?;
    let _filter = parameters.pop()?;
    let file = parameters.pop()?;
    let dir = parameters.pop()?;
    let mode_int = parameters.pop_int()?;
    let title = parameters.pop()?;
    let this = parameters.pop()?;

    let vm = thread.vm()?;
    let title_str = if title.is_null() {
        String::new()
    } else {
        title.as_string()?
    };
    let dir_str = if dir.is_null() {
        None
    } else {
        Some(dir.as_string()?)
    };
    let file_str = if file.is_null() {
        None
    } else {
        Some(file.as_string()?)
    };
    let mode = if mode_int == 1 {
        FileDialogMode::Save
    } else if multiple {
        FileDialogMode::OpenMultiple
    } else {
        FileDialogMode::Open
    };
    let req = FileDialogRequest {
        mode,
        title: title_str,
        directory: dir_str,
        default_file: file_str,
        filters: Vec::new(),
        parent: None,
    };

    let selected = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.show_file_dialog(req)?
    } else {
        None
    };

    if let Some(files) = selected
        && let Some(first) = files.first()
        && !this.is_null()
    {
        let first_path = first.path.as_deref().unwrap_or(&first.name);
        let parent_dir = std::path::Path::new(first_path)
            .parent()
            .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
        let dir_val = parent_dir.to_object(&thread).await?;
        let mut names = Vec::with_capacity(files.len());
        for f in &files {
            if let Some(p) = &f.path
                && let Some(policy) = vm.sandbox_policy()
            {
                if mode == FileDialogMode::Save {
                    policy.allow_write_path(p);
                } else {
                    policy.allow_read_path(p);
                }
            }
            names.push(f.name.as_str().to_object(&thread).await?);
        }
        let str_arr_class = vm.class("[Ljava/lang/String;").await?;
        let names_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_class, names))?,
        )
        .await?;
        let _ = thread
            .invoke(
                "sun/awt/X11/GtkFileDialogPeer",
                "setFileInternal(Ljava/lang/String;[Ljava/lang/String;)V",
                &[this, dir_val, names_arr],
            )
            .await;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/GtkFileDialogPeer.setBounds(IIIII)V", Any)]
pub fn set_bounds<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _op = parameters.pop_int()?;
    let _h = parameters.pop_int()?;
    let _w = parameters.pop_int()?;
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/GtkFileDialogPeer.toFront()V", Any)]
pub fn to_front<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}
