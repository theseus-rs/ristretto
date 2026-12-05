use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode;

#[intrinsic_method("sun/io/Win32ErrorMode.setErrorMode(J)J", Any)]
pub fn set_error_mode<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let error_mode = parameters.pop_long()?;
    #[expect(clippy::cast_possible_truncation)]
    let mode_u32 = error_mode.cast_unsigned() as u32;
    #[expect(unsafe_code)]
    // SAFETY: `SetErrorMode` is a standard Win32 API accepting any bitmask of `SEM_*` flags.
    let previous = unsafe { SetErrorMode(mode_u32) };
    Ok(Some(Value::Long(i64::from(previous))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_set_error_mode() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let previous = set_error_mode(thread.clone(), Parameters::new(vec![Value::Long(1)]))?;
        let saved = previous.expect("error mode").as_i64()?;
        let second = set_error_mode(thread, Parameters::new(vec![Value::Long(saved)]))?;
        assert_eq!(second, Some(Value::Long(1)));
        Ok(())
    }
}
