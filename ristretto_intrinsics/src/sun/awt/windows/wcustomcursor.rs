use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WCustomCursor.createCursorIndirect([I[BIIIII)V", Any)]
pub fn create_cursor_indirect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y_hot_spot = parameters.pop_int()?;
    let x_hot_spot = parameters.pop_int()?;
    let n_h = parameters.pop_int()?;
    let n_w = parameters.pop_int()?;
    let _n_ss = parameters.pop_int()?;
    let _and_mask = parameters.pop()?;
    let int_raster_data = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);

    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let handle = win_state.next_handle();
    let pixels: Vec<u32> = if int_raster_data.is_null() {
        Vec::new()
    } else {
        int_raster_data
            .as_int_vec_ref()?
            .iter()
            .map(|&p| p.cast_unsigned())
            .collect()
    };
    win_state
        .custom_cursors
        .write()
        .insert(handle, (n_w, n_h, x_hot_spot, y_hot_spot, pixels));
    if !this.is_null()
        && let Ok(mut obj) = this.as_object_mut()
    {
        let _ = obj.set_value("pData", Value::Long(handle));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WCustomCursor.getCursorHeight()I", Any)]
pub fn get_cursor_height<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(32)))
}

#[intrinsic_method("sun/awt/windows/WCustomCursor.getCursorWidth()I", Any)]
pub fn get_cursor_width<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_wcustomcursor_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_cursor_width(thread.clone(), Parameters::default())?,
            Some(Value::Int(32))
        );
        assert_eq!(
            get_cursor_height(thread.clone(), Parameters::default())?,
            Some(Value::Int(32))
        );
        assert_eq!(
            create_cursor_indirect(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(32),
                    Value::Int(32),
                    Value::Int(32),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
