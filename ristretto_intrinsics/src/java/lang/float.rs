use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use zerocopy::transmute;

/// Zero-refcount fast path for `Float.floatToRawIntBits(F)I`.
///
/// # Errors
/// Never returns an error; returns `Ok(None)` if arguments do not match `(float)`.
pub fn float_to_raw_int_bits_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Float(float)] = args else {
        return Ok(None);
    };
    let bits: i32 = transmute!(float.to_bits());
    Ok(Some(BorrowedReturn::Int(bits)))
}

#[intrinsic_method(
    "java/lang/Float.floatToRawIntBits(F)I",
    Any,
    fast_sync = float_to_raw_int_bits_fast
)]
pub fn float_to_raw_int_bits<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let float = parameters.pop_float()?;
    let bits: i32 = transmute!(float.to_bits());
    Ok(Some(Value::Int(bits)))
}

/// Zero-refcount fast path for `Float.intBitsToFloat(I)F`.
///
/// # Errors
/// Never returns an error; returns `Ok(None)` if arguments do not match `(int)`.
pub fn int_bits_to_float_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Int(integer)] = args else {
        return Ok(None);
    };
    let bits: u32 = transmute!(*integer);
    Ok(Some(BorrowedReturn::Float(f32::from_bits(bits))))
}

#[intrinsic_method(
    "java/lang/Float.intBitsToFloat(I)F",
    Any,
    fast_sync = int_bits_to_float_fast
)]
pub fn int_bits_to_float<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let integer = parameters.pop_int()?;
    #[expect(clippy::cast_sign_loss)]
    let float = f32::from_bits(integer as u32);
    Ok(Some(Value::Float(float)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_float_to_raw_int_bits() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_float(42.0);
        let result = float_to_raw_int_bits(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(1_109_917_696)));
        Ok(())
    }

    #[tokio::test]
    async fn test_int_bits_to_float() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_int(1_109_917_696);
        let result = int_bits_to_float(thread, parameters)?;
        assert_eq!(result, Some(Value::Float(42.0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_float_fast_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(float_to_raw_int_bits_fast(&thread, &[])?.is_none());
        assert!(matches!(
            float_to_raw_int_bits_fast(&thread, &[BorrowedValue::Float(42.0)])?,
            Some(BorrowedReturn::Int(1_109_917_696))
        ));
        assert!(int_bits_to_float_fast(&thread, &[])?.is_none());
        let res = int_bits_to_float_fast(&thread, &[BorrowedValue::Int(1_109_917_696)])?;
        assert!(matches!(
            res,
            Some(BorrowedReturn::Float(v)) if v.to_bits() == 42.0f32.to_bits()
        ));
        Ok(())
    }
}
