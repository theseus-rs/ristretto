pub(crate) mod allocation;
pub(crate) mod get;
pub(crate) mod set;
#[cfg(test)]
mod tests_access;
#[cfg(test)]
mod tests_allocation;
#[cfg(test)]
mod tests_widening;

pub use allocation::*;
pub use get::*;
pub use set::*;

use ristretto_types::JavaError::{ArrayIndexOutOfBoundsException, IllegalArgumentException};
use ristretto_types::Result;

/// Convert a Java int index to a Rust usize, returning `ArrayIndexOutOfBoundsException` for
/// negative values instead of propagating a conversion error.
fn to_array_index(index: i32, array_len: usize) -> Result<usize> {
    usize::try_from(index).map_err(|_| {
        ristretto_types::Error::from(ArrayIndexOutOfBoundsException {
            index,
            length: array_len,
        })
    })
}

/// Return an `IllegalArgumentException` indicating the argument is not an array of the
/// expected type.
fn illegal_argument(expected: &str) -> ristretto_types::Error {
    IllegalArgumentException(["argument type mismatch: expected ", expected, " array"].concat())
        .into()
}

/// Return an `IllegalArgumentException` indicating the argument is not an array.
fn not_an_array() -> ristretto_types::Error {
    IllegalArgumentException("Argument is not an array".to_string()).into()
}

/// Set an element in a typed array slice, returning `ArrayIndexOutOfBoundsException` on failure.
fn set_array_element<T>(array: &mut [T], index: i32, value: T) -> Result<()> {
    let len = array.len();
    let idx = to_array_index(index, len)?;
    let element = array.get_mut(idx).ok_or_else(|| {
        ristretto_types::Error::from(ArrayIndexOutOfBoundsException { index, length: len })
    })?;
    *element = value;
    Ok(())
}

/// Get an element from a typed array slice, returning `ArrayIndexOutOfBoundsException` on failure.
fn get_array_element<T: Copy>(array: &[T], index: i32) -> Result<T> {
    let idx = to_array_index(index, array.len())?;
    array.get(idx).copied().ok_or_else(|| {
        ArrayIndexOutOfBoundsException {
            index,
            length: array.len(),
        }
        .into()
    })
}
