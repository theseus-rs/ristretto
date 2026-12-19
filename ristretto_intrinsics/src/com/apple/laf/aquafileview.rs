use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::path::Path;
use std::sync::Arc;

const K_LS_ITEM_INFO_IS_PLAIN_FILE: i32 = 1;
const K_LS_ITEM_INFO_IS_PACKAGE: i32 = 2;
const K_LS_ITEM_INFO_IS_APPLICATION: i32 = 4;
const K_LS_ITEM_INFO_IS_CONTAINER: i32 = 8;
const K_LS_ITEM_INFO_IS_SYMLINK: i32 = 32;
const K_LS_ITEM_INFO_IS_INVISIBLE: i32 = 64;

fn decode_path_bytes(val: &Value) -> Result<Option<String>> {
    if val.is_null() {
        return Ok(None);
    }
    let bytes: Vec<u8> = val
        .as_byte_vec_ref()?
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b.cast_unsigned())
        .collect();
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

#[intrinsic_method(
    "com/apple/laf/AquaFileView.getNativeDisplayName([BZ)Ljava/lang/String;",
    Any
)]
pub async fn get_native_display_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_directory = parameters.pop_bool()?;
    let path_bytes = parameters.pop()?;
    let Some(path_str) = decode_path_bytes(&path_bytes)? else {
        return Ok(Some(Value::Object(None)));
    };
    let path = Path::new(&path_str);
    let display = path
        .file_name()
        .map_or_else(|| path_str.clone(), |n| n.to_string_lossy().into_owned());
    Ok(Some(display.as_str().to_object(&thread).await?))
}

#[intrinsic_method("com/apple/laf/AquaFileView.getNativeLSInfo([BZ)I", Any)]
pub fn get_native_ls_info<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_directory = parameters.pop_bool()?;
    let path_bytes = parameters.pop()?;
    let Some(path_str) = decode_path_bytes(&path_bytes)? else {
        return Ok(Some(Value::Int(0)));
    };
    let path = Path::new(&path_str);
    let mut flags = 0i32;
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            flags |= K_LS_ITEM_INFO_IS_SYMLINK;
        }
        if meta.is_dir() {
            flags |= K_LS_ITEM_INFO_IS_CONTAINER;
        } else if meta.is_file() {
            flags |= K_LS_ITEM_INFO_IS_PLAIN_FILE;
        }
    } else if is_directory {
        flags |= K_LS_ITEM_INFO_IS_CONTAINER;
    } else {
        flags |= K_LS_ITEM_INFO_IS_PLAIN_FILE;
    }
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.starts_with('.') {
            flags |= K_LS_ITEM_INFO_IS_INVISIBLE;
        }
        if let Some(ext) = path.extension() {
            if ext.eq_ignore_ascii_case("app") {
                flags |= K_LS_ITEM_INFO_IS_PACKAGE | K_LS_ITEM_INFO_IS_APPLICATION;
            } else if ext.eq_ignore_ascii_case("bundle") || ext.eq_ignore_ascii_case("framework") {
                flags |= K_LS_ITEM_INFO_IS_PACKAGE;
            }
        }
    }
    Ok(Some(Value::Int(flags)))
}

#[intrinsic_method(
    "com/apple/laf/AquaFileView.getNativeMachineName()Ljava/lang/String;",
    Any
)]
pub async fn get_native_machine_name<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let name = whoami::hostname().unwrap_or_else(|_| "Mac".to_string());
    Ok(Some(name.as_str().to_object(&thread).await?))
}

#[intrinsic_method(
    "com/apple/laf/AquaFileView.getNativePathForResolvedAlias([BZ)Ljava/lang/String;",
    Any
)]
pub async fn get_native_path_for_resolved_alias<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _is_directory = parameters.pop_bool()?;
    let absolute_path = parameters.pop()?;
    let Some(path_str) = decode_path_bytes(&absolute_path)? else {
        return Ok(Some(Value::Object(None)));
    };
    let Ok(resolved) = std::fs::canonicalize(&path_str) else {
        return Ok(Some(Value::Object(None)));
    };
    let resolved_str = resolved.to_string_lossy().into_owned();
    if resolved_str == path_str {
        return Ok(Some(Value::Object(None)));
    }
    Ok(Some(resolved_str.as_str().to_object(&thread).await?))
}

#[intrinsic_method(
    "com/apple/laf/AquaFileView.getNativePathToSharedJDKBundle()Ljava/lang/String;",
    Any
)]
pub async fn get_native_path_to_shared_jdk_bundle<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let home = vm.java_home().to_string_lossy().into_owned();
    Ok(Some(home.as_str().to_object(&thread).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[tokio::test]
    async fn test_aqua_file_view() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let raw: Vec<i8> = b"/Applications/TextEdit.app"
            .iter()
            .map(|&b| b.cast_signed())
            .collect();
        let bytes = Value::new_object(vm.garbage_collector(), Reference::from(raw));
        let name = get_native_display_name(
            thread.clone(),
            Parameters::new(vec![bytes.clone(), Value::from(true)]),
        )
        .await?
        .expect("name");
        assert_eq!(name.as_string()?, "TextEdit.app");

        let Some(Value::Int(info)) = get_native_ls_info(
            thread.clone(),
            Parameters::new(vec![bytes, Value::from(true)]),
        )?
        else {
            panic!("expected ls info");
        };
        assert_ne!(info & K_LS_ITEM_INFO_IS_APPLICATION, 0);

        let host = get_native_machine_name(thread.clone(), Parameters::default())
            .await?
            .expect("host");
        assert!(!host.as_string()?.is_empty());

        assert_eq!(
            get_native_path_for_resolved_alias(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::from(false)]),
            )
            .await?,
            Some(Value::Object(None))
        );

        let bundle = get_native_path_to_shared_jdk_bundle(thread, Parameters::default())
            .await?
            .expect("bundle");
        assert!(!bundle.is_null());
        Ok(())
    }
}
