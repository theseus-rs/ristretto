use ristretto_classfile::JAVA_25;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

#[intrinsic_method(
    "jdk/jpackage/internal/ShortPathUtils.getShortPath(Ljava/lang/String;)Ljava/lang/String;",
    Equal(JAVA_25)
)]
pub async fn get_short_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_long_path = parameters.pop_reference()?;
    let Some(long_path_ref) = j_long_path else {
        return Ok(Some(Value::Object(None)));
    };
    let Ok(long_path) = Value::Object(Some(long_path_ref)).as_string() else {
        return Ok(Some(Value::Object(None)));
    };

    let wide: Vec<u16> = long_path.encode_utf16().chain(std::iter::once(0)).collect();
    #[expect(unsafe_code)]
    // SAFETY: `wide` is NUL-terminated UTF-16; querying buffer length with null destination and
    // zero length is documented by `GetShortPathNameW`.
    let required = unsafe { GetShortPathNameW(wide.as_ptr(), ptr::null_mut(), 0) };
    if required == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let Ok(buf_len) = usize::try_from(required) else {
        return Ok(Some(Value::Object(None)));
    };
    let mut buffer = vec![0u16; buf_len];
    #[expect(unsafe_code)]
    // SAFETY: `buffer` has capacity `required` UTF-16 code units.
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), required) };
    if written == 0 || written >= required {
        return Ok(Some(Value::Object(None)));
    }
    let Ok(written_len) = usize::try_from(written) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(slice) = buffer.get(..written_len) else {
        return Ok(Some(Value::Object(None)));
    };
    let short_path = String::from_utf16_lossy(slice);
    let value = short_path.to_object(&thread).await?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_short_path() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_short_path(thread, Parameters::new(vec![Value::Object(None)])).await?;
        assert_eq!(result, Some(Value::Object(None)));
        Ok(())
    }
}
