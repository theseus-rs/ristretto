use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;
use zerocopy::transmute;

/// Zero-refcount fast path for `Double.doubleToRawLongBits(D)J`.
///
/// # Errors
/// Never returns an error; returns `Ok(None)` if arguments do not match `(double)`.
pub fn double_to_raw_long_bits_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Double(double)] = args else {
        return Ok(None);
    };
    let bits: i64 = transmute!(double.to_bits());
    Ok(Some(BorrowedReturn::Long(bits)))
}

#[intrinsic_method(
    "java/lang/Double.doubleToRawLongBits(D)J",
    Any,
    fast_sync = double_to_raw_long_bits_fast
)]
pub fn double_to_raw_long_bits<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let double = parameters.pop_double()?;
    let bits: i64 = transmute!(double.to_bits());
    Ok(Some(Value::Long(bits)))
}

/// Zero-refcount fast path for `Double.longBitsToDouble(J)D`.
///
/// # Errors
/// Never returns an error; returns `Ok(None)` if arguments do not match `(long)`.
pub fn long_bits_to_double_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [BorrowedValue::Long(long)] = args else {
        return Ok(None);
    };
    let bits: u64 = transmute!(*long);
    Ok(Some(BorrowedReturn::Double(f64::from_bits(bits))))
}

#[intrinsic_method(
    "java/lang/Double.longBitsToDouble(J)D",
    Any,
    fast_sync = long_bits_to_double_fast
)]
pub fn long_bits_to_double<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let long = parameters.pop_long()?;
    #[expect(clippy::cast_sign_loss)]
    let bits = long as u64;
    let double = f64::from_bits(bits);
    Ok(Some(Value::Double(double)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_double_to_raw_long_bits() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_double(42.0);
        let value = double_to_raw_long_bits(thread, parameters)?;
        assert_eq!(Some(Value::Long(4_631_107_791_820_423_168)), value);
        Ok(())
    }

    #[tokio::test]
    async fn test_long_bits_to_double() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(4_631_107_791_820_423_168);
        let value = long_bits_to_double(thread, parameters)?;
        assert_eq!(Some(Value::Double(42.0)), value);
        Ok(())
    }

    #[tokio::test]
    async fn test_double_fast_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(double_to_raw_long_bits_fast(&thread, &[])?.is_none());
        assert!(matches!(
            double_to_raw_long_bits_fast(&thread, &[BorrowedValue::Double(42.0)])?,
            Some(BorrowedReturn::Long(4_631_107_791_820_423_168))
        ));
        assert!(long_bits_to_double_fast(&thread, &[])?.is_none());
        let res =
            long_bits_to_double_fast(&thread, &[BorrowedValue::Long(4_631_107_791_820_423_168)])?;
        assert!(matches!(
            res,
            Some(BorrowedReturn::Double(v)) if v.to_bits() == 42.0f64.to_bits()
        ));
        Ok(())
    }
}
