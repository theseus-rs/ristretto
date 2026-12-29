use crate::Error::InvalidConstantPoolIndex;
use crate::byte_reader::ByteReader;
use crate::constant::Constant;
use crate::error::Result;
use byteorder::{BigEndian, WriteBytesExt};

mod accessors;
mod display;
mod iterator;
#[cfg(test)]
mod tests;

pub use iterator::ConstantPoolIterator;

/// Constant pool.
///
/// The constant pool is a table of structures representing various string constants, class and
/// interface names, field names, and other constants that are referred to within the `ClassFile`
/// structure and its substructures.
///
/// # Examples
///
/// ```rust
/// use ristretto_classfile::{Constant, ConstantPool};
///
/// let mut constant_pool = ConstantPool::new();
/// constant_pool.add_utf8("Hello, World!")?;
/// constant_pool.add_class("java/lang/Object")?;
/// # Ok::<(), ristretto_classfile::Error>(())
/// ```
///
///  # References
///
/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4>
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConstantPool<'a> {
    constants: Vec<ConstantEntry<'a>>,
}

impl<'a> ConstantPool<'a> {
    /// Create a new constant pool.
    ///
    /// Creates an empty constant pool with a placeholder entry at index 0.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let constant_pool = ConstantPool::new();
    /// assert_eq!(0, constant_pool.len());
    /// ```
    #[must_use]
    pub fn new() -> Self {
        // The constant pool is 1-based, so the first entry is a placeholder.
        Self {
            constants: vec![ConstantEntry::Placeholder],
        }
    }

    /// Convert this `ConstantPool` into one with `'static` lifetime by cloning all borrowed data.
    #[must_use]
    pub fn into_owned(self) -> ConstantPool<'static> {
        ConstantPool {
            constants: self
                .constants
                .into_iter()
                .map(|entry| match entry {
                    ConstantEntry::Constant(c) => ConstantEntry::Constant(c.into_owned()),
                    ConstantEntry::Placeholder => ConstantEntry::Placeholder,
                })
                .collect(),
        }
    }

    /// Push a constant to the pool.
    ///
    /// Adds a constant to the pool without returning its index. For Long and Double constants, an
    /// additional placeholder entry is added.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    /// assert_eq!(1, constant_pool.len());
    /// ```
    pub fn push(&mut self, constant: Constant<'a>) {
        let add_placeholder = matches!(constant, Constant::Long(_) | Constant::Double(_));
        self.constants.push(ConstantEntry::Constant(constant));
        if add_placeholder {
            self.constants.push(ConstantEntry::Placeholder);
        }
    }

    /// Add a constant to the pool and return the index.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add(Constant::Integer(42))?;
    /// assert_eq!(1, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    pub fn add(&mut self, constant: Constant<'a>) -> Result<u16> {
        let slots = if matches!(constant, Constant::Long(_) | Constant::Double(_)) {
            2
        } else {
            1
        };
        u16::try_from(self.constants.len() + slots)?;
        // Logically the index is self.len() + 1.  However, since the constant pool is one based a
        // placeholder is added as the first entry, we can just use the length of the constants
        // vector to obtain the new index value.
        let index = u16::try_from(self.constants.len())?;
        self.push(constant);
        Ok(index)
    }

    /// Get a constant from the pool by index; indexes are 1-based.
    ///
    /// Returns None if the index is out of bounds.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    /// assert_eq!(Some(&Constant::Integer(42)), constant_pool.get(1));
    /// assert_eq!(None, constant_pool.get(0)); // Index 0 is invalid
    /// assert_eq!(None, constant_pool.get(2)); // Index out of bounds
    /// ```
    ///
    /// # References
    ///
    /// - [JVMS §4.1](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.1:~:text=The%20constant_pool%20table%20is%20indexed%20from%201%20to%20constant_pool_count%20%2D%201.)
    #[must_use]
    pub fn get(&self, index: u16) -> Option<&Constant<'a>> {
        self.try_get(index).ok()
    }

    /// Get a constant from the pool by index; indexes are 1-based.
    ///
    /// Returns an error if the index is out of bounds.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool, Error};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    /// assert!(constant_pool.try_get(1).is_ok());
    /// assert!(matches!(constant_pool.try_get(0), Err(Error::InvalidConstantPoolIndex(0))));
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds.
    ///
    /// # References
    ///
    /// - [JVMS §4.1](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.1:~:text=The%20constant_pool%20table%20is%20indexed%20from%201%20to%20constant_pool_count%20%2D%201.)
    pub fn try_get(&self, index: u16) -> Result<&Constant<'a>> {
        let constant_entry = self.constants.get(index as usize);
        match constant_entry {
            Some(ConstantEntry::Constant(constant)) => Ok(constant),
            _ => Err(InvalidConstantPoolIndex(index)),
        }
    }

    /// Set a constant in the pool at the given index; indexes are 1-based.
    ///
    /// This replaces an existing constant at the given index. Use with caution as it can break
    /// references to the replaced constant.
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or points to a placeholder entry.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::utf8("original"));
    /// constant_pool.set(1, Constant::utf8("modified"))?;
    /// assert_eq!(
    ///     &Constant::utf8("modified"),
    ///     constant_pool.try_get(1)?
    /// );
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    pub fn set(&mut self, index: u16, constant: Constant<'a>) -> Result<()> {
        let previous = self.try_get(index)?;
        let wide = |value: &Constant<'_>| matches!(value, Constant::Long(_) | Constant::Double(_));
        if wide(previous) != wide(&constant) {
            return Err(crate::Error::IoError(
                "Replacing a constant cannot change its slot width".to_string(),
            ));
        }
        let constant_entry = self.constants.get_mut(index as usize);
        match constant_entry {
            Some(entry @ ConstantEntry::Constant(_)) => {
                *entry = ConstantEntry::Constant(constant);
                Ok(())
            }
            _ => Err(InvalidConstantPoolIndex(index)),
        }
    }

    /// Get the number of constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// assert_eq!(0, constant_pool.len());
    /// constant_pool.push(Constant::Integer(42));
    /// assert_eq!(1, constant_pool.len());
    /// ```
    #[must_use]
    pub fn len(&self) -> usize {
        self.constants.len() - 1
    }

    /// Check if the pool is empty.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// assert!(constant_pool.is_empty());
    /// constant_pool.push(Constant::Integer(42));
    /// assert!(!constant_pool.is_empty());
    /// ```
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Get an iterator over the constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    /// constant_pool.push(Constant::utf8("Hello"));
    ///
    /// let mut iterator = constant_pool.iter();
    /// assert_eq!(Some(&Constant::Integer(42)), iterator.next());
    /// assert_eq!(Some(&Constant::utf8("Hello")), iterator.next());
    /// assert_eq!(None, iterator.next());
    /// ```
    #[must_use]
    pub fn iter<'b>(&'b self) -> ConstantPoolIterator<'a, 'b> {
        ConstantPoolIterator::new(self)
    }

    /// Deserialize the `ConstantPool` from bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the bytes are not a valid constant pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    /// use ristretto_classfile::byte_reader::ByteReader;
    ///
    /// let bytes = vec![0, 2, 3, 0, 0, 0, 42]; // constant_pool_count=2, Integer=42
    /// let mut reader = ByteReader::new(&bytes);
    /// let constant_pool = ConstantPool::from_bytes(&mut reader)?;
    /// assert_eq!(1, constant_pool.len());
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    #[inline]
    pub fn from_bytes<'b>(bytes: &mut ByteReader<'b>) -> Result<ConstantPool<'b>> {
        let raw_count = bytes.read_u16()?;
        if raw_count == 0 {
            return Err(crate::Error::IoError(
                "Invalid constant pool count".to_string(),
            ));
        }
        let target_len = raw_count as usize;
        let mut constants = Vec::with_capacity(target_len.min(bytes.remaining() / 3 + 1));
        constants.push(ConstantEntry::Placeholder);

        while constants.len() < target_len {
            let constant = Constant::from_bytes(bytes)?;
            let add_placeholder = matches!(constant, Constant::Long(_) | Constant::Double(_));
            if add_placeholder && constants.len() + 1 >= target_len {
                return Err(crate::Error::IoError(
                    "Two-slot constant exceeds constant_pool_count".to_string(),
                ));
            }
            constants.push(ConstantEntry::Constant(constant));
            if add_placeholder {
                constants.push(ConstantEntry::Placeholder);
            }
        }

        Ok(ConstantPool { constants })
    }

    /// Deserialize an owned `ConstantPool<'static>` in a single pass, avoiding the second
    /// vector allocation and entry copy of `ConstantPool::from_bytes(...).into_owned()`.
    #[inline]
    pub(crate) fn from_bytes_owned(bytes: &mut ByteReader<'_>) -> Result<ConstantPool<'static>> {
        let raw_count = bytes.read_u16()?;
        if raw_count == 0 {
            return Err(crate::Error::IoError(
                "Invalid constant pool count".to_string(),
            ));
        }
        let target_len = raw_count as usize;
        let mut constants = Vec::with_capacity(target_len.min(bytes.remaining() / 3 + 1));
        constants.push(ConstantEntry::Placeholder);

        while constants.len() < target_len {
            let constant = Constant::from_bytes_owned(bytes)?;
            let add_placeholder = matches!(constant, Constant::Long(_) | Constant::Double(_));
            if add_placeholder && constants.len() + 1 >= target_len {
                return Err(crate::Error::IoError(
                    "Two-slot constant exceeds constant_pool_count".to_string(),
                ));
            }
            constants.push(ConstantEntry::Constant(constant));
            if add_placeholder {
                constants.push(ConstantEntry::Placeholder);
            }
        }

        Ok(ConstantPool { constants })
    }

    /// Fast constant pool lookup using unchecked indexing.
    /// Only for internal use where index is known to be valid.
    #[inline]
    pub(crate) fn get_unchecked(&self, index: u16) -> Option<&Constant<'a>> {
        let idx = index as usize;
        if idx < self.constants.len() {
            // SAFETY: We just bounds-checked idx
            #[expect(unsafe_code)]
            match unsafe { self.constants.get_unchecked(idx) } {
                ConstantEntry::Constant(c) => Some(c),
                ConstantEntry::Placeholder => None,
            }
        } else {
            None
        }
    }

    /// Serialize the `ConstantPool` to bytes.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    ///
    /// let mut bytes = Vec::new();
    /// constant_pool.to_bytes(&mut bytes)?;
    /// assert_eq!(&[0, 2, 3, 0, 0, 0, 42], bytes.as_slice()); // constant_pool_count=2, Integer=42
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    pub fn to_bytes(&self, bytes: &mut Vec<u8>) -> Result<()> {
        let constant_pool_count = u16::try_from(self.constants.len())?;
        bytes.write_u16::<BigEndian>(constant_pool_count)?;
        for constant_entry in &self.constants {
            if let ConstantEntry::Constant(constant) = constant_entry {
                constant.to_bytes(bytes)?;
            }
        }
        Ok(())
    }
}

impl Default for ConstantPool<'_> {
    /// Create a new empty constant pool.
    ///
    /// This is equivalent to calling `ConstantPool::new()`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    /// use std::default::Default;
    ///
    /// let constant_pool = ConstantPool::default();
    /// assert_eq!(0, constant_pool.len());
    /// assert!(constant_pool.is_empty());
    ///
    /// // Using Default trait
    /// let constant_pool: ConstantPool = Default::default();
    /// assert_eq!(0, constant_pool.len());
    /// ```
    fn default() -> Self {
        Self::new()
    }
}

/// Entry in the constant pool.
///
/// The constant pool uses a 1-based indexing scheme, where valid indices are in the range `[1, constant_pool_count-1]`.
/// Additionally, certain constants (long and double) occupy two slots in the constant pool.
///
/// This enum represents either an actual constant or a placeholder entry used for:
/// 1. The 0 index position (since constant pool is 1-based)
/// 2. The slot following a long or double constant
///
/// # Examples
///
/// ```text
/// use ristretto_classfile::{Constant, ConstantPool};
///
/// let mut constant_pool = ConstantPool::new();
/// constant_pool.push(Constant::Long(42)); // Adds a constant entry and a placeholder entry
/// assert_eq!(2, constant_pool.len()); // Long takes two slots
/// ```
///
/// # References
///
/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.5>
#[derive(Clone, Debug, Eq, PartialEq)]
enum ConstantEntry<'a> {
    /// An actual constant in the pool.
    Constant(Constant<'a>),

    /// A placeholder entry in the constant pool.
    ///
    /// Used for two purposes:
    /// 1. The constant pool is one-based; a placeholder is added at position 0 to facilitate
    ///    one-based indexing without needing to calculate an offset.
    /// 2. The JVM specification requires 8-byte constants (double and long) to take two consecutive
    ///    positions in the constant pool. This implementation uses the placeholder as the second
    ///    position for these 8-byte constants.
    Placeholder,
}

#[cfg(test)]
mod extra_tests {
    use super::*;

    #[test]
    fn covers_constant_pool_set_width_and_from_bytes_errors() {
        let mut cp = ConstantPool::new();
        let idx = cp.add_integer(1).unwrap();
        assert!(cp.set(idx, Constant::Long(2)).is_err());
        assert!(cp.set(idx, Constant::Integer(3)).is_ok());

        // count == 0 error in both from_bytes and from_bytes_owned
        let zero_count = [0u8, 0];
        assert!(ConstantPool::from_bytes(&mut ByteReader::new(&zero_count)).is_err());
        assert!(ConstantPool::from_bytes_owned(&mut ByteReader::new(&zero_count)).is_err());

        // Long (tag 5, 8 bytes) in last slot of count=2 (only 1 slot available)
        let trunc_long = [0u8, 2, 5, 0, 0, 0, 0, 0, 0, 0, 1];
        assert!(ConstantPool::from_bytes(&mut ByteReader::new(&trunc_long)).is_err());
        assert!(ConstantPool::from_bytes_owned(&mut ByteReader::new(&trunc_long)).is_err());
    }
}
