use crate::sun::java2d::pipe::buffered_pipeline::mask_fill_direct;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLMaskFill.maskFill(IIIIIII[B)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn mask_fill<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mask_val = parameters.pop()?;
    let _mask_len = parameters.pop_int()?;
    let mask_scan = parameters.pop_int()?;
    let mask_off = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();

    let mask_bytes: Option<Vec<u8>> = if mask_val.is_null() {
        None
    } else {
        Some(
            mask_val
                .as_byte_vec_ref()?
                .iter()
                .map(|&b| b.cast_unsigned())
                .collect(),
        )
    };
    let vm = thread.vm()?;
    mask_fill_direct(
        vm.as_ref(),
        x,
        y,
        w,
        h,
        mask_off,
        mask_scan,
        mask_bytes.as_deref(),
    )?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mask_fill() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            mask_fill(
                thread,
                Parameters::new(vec![
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
