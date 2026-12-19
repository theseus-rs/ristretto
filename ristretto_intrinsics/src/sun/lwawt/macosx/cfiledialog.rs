use crate::sun::awt::display_state::AwtDisplayState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    FileDialogMode, FileDialogRequest, JavaObject, Parameters, Result, Thread, VM,
};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CFileDialog.nativeRunFileDialog(Ljava/lang/String;IZZZZLjava/lang/String;Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn native_run_file_dialog<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    let directory = parameters.pop()?;
    let _has_filter = parameters.pop_bool()?;
    let choose_directories = parameters.pop_bool()?;
    let _navigate_apps = parameters.pop_bool()?;
    let multiple_mode = parameters.pop_bool()?;
    let mode_int = parameters.pop_int()?;
    let title = parameters.pop()?;
    let _this = parameters.pop().ok();

    let vm = thread.vm()?;
    let Some(backend) = AwtDisplayState::backend(vm.as_ref()) else {
        return Ok(Some(Value::Object(None)));
    };
    let mode = if mode_int == 1 {
        FileDialogMode::Save
    } else if choose_directories {
        FileDialogMode::Directory
    } else if multiple_mode {
        FileDialogMode::OpenMultiple
    } else {
        FileDialogMode::Open
    };
    let req = FileDialogRequest {
        mode,
        title: if title.is_null() {
            String::new()
        } else {
            title.as_string()?
        },
        directory: if directory.is_null() {
            None
        } else {
            Some(directory.as_string()?)
        },
        default_file: if file.is_null() {
            None
        } else {
            Some(file.as_string()?)
        },
        filters: Vec::new(),
        parent: None,
    };

    let Some(files) = backend.show_file_dialog(req)? else {
        return Ok(Some(Value::Object(None)));
    };
    if files.is_empty() {
        return Ok(Some(Value::Object(None)));
    }

    let mut path_objs = Vec::with_capacity(files.len());
    for f in &files {
        let full = f.path.as_deref().unwrap_or(&f.name);
        if let Some(p) = &f.path
            && let Some(policy) = vm.sandbox_policy()
        {
            if mode == FileDialogMode::Save {
                policy.allow_write_path(p);
            } else {
                policy.allow_read_path(p);
            }
        }
        path_objs.push(full.to_object(&thread).await?);
    }

    let str_arr_class = vm.class("[Ljava/lang/String;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((str_arr_class, path_objs))?,
    )
    .await?;
    Ok(Some(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_native_run_file_dialog() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = native_run_file_dialog(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::from(false),
                Value::from(false),
                Value::from(false),
                Value::from(false),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }
}
