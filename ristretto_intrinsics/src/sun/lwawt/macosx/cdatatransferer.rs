use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/lwawt/macosx/CDataTransferer.formatForIndex(J)Ljava/lang/String;",
    Any
)]
pub async fn format_for_index<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let name = mac.pasteboard_formats.read().get(&index).cloned();
    match name {
        Some(n) => Ok(Some(n.as_str().to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method(
    "sun/lwawt/macosx/CDataTransferer.nativeDragQueryFile([B)[Ljava/lang/String;",
    Any
)]
pub async fn native_drag_query_file<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes_val = parameters.pop()?;
    if bytes_val.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let raw: Vec<u8> = bytes_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let mut paths = Vec::new();
    for chunk in raw.split(|&b| b == 0 || b == b'\n' || b == b'\r') {
        if !chunk.is_empty() {
            let s = String::from_utf8_lossy(chunk).into_owned();
            paths.push(s.as_str().to_object(&thread).await?);
        }
    }
    let vm = thread.vm()?;
    let arr_class = vm.class("[Ljava/lang/String;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((arr_class, paths))?,
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CDataTransferer.registerFormatWithPasteboard(Ljava/lang/String;)J",
    Any
)]
pub fn register_format_with_pasteboard<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let newformat = parameters.pop()?;
    let _this = parameters.pop().ok();
    if newformat.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let name = newformat.as_string()?;
    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let id = mac.register_pasteboard_format(&name);
    Ok(Some(Value::Long(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_data_transferer_formats() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let fmt_name = "public.utf8-plain-text".to_object(&thread).await?;
        let Some(Value::Long(id)) =
            register_format_with_pasteboard(thread.clone(), Parameters::new(vec![fmt_name]))?
        else {
            panic!("expected long format id");
        };
        assert_ne!(id, 0);
        let resolved = format_for_index(thread.clone(), Parameters::new(vec![Value::Long(id)]))
            .await?
            .expect("name");
        assert_eq!(resolved.as_string()?, "public.utf8-plain-text");
        assert_eq!(
            native_drag_query_file(thread, Parameters::new(vec![Value::Object(None)])).await?,
            Some(Value::Object(None))
        );
        Ok(())
    }
}
