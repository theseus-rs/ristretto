use super::{ConstantEntry, ConstantPool};
use crate::constant::Constant;

/// Iterator over constants in a constant pool.
///
/// This struct provides a convenient way to iterate over all constants in a constant pool, skipping
/// placeholder entries automatically.
///
/// # Examples
///
/// ```text
/// use ristretto_classfile::{Constant, ConstantPool};
///
/// let mut constant_pool = ConstantPool::new();
/// constant_pool.add_utf8("foo")?;
/// constant_pool.add_long(42)?; // Long constants take two slots
/// constant_pool.add_integer(3)?;
///
/// // Using the iterator directly
/// let mut iterator = constant_pool.iter();
/// assert_eq!(Some(&Constant::utf8("foo")), iterator.next());
/// assert_eq!(Some(&Constant::Long(42)), iterator.next());
/// assert_eq!(Some(&Constant::Integer(3)), iterator.next());
/// assert_eq!(None, iterator.next());
///
/// // Or with a for loop
/// for constant in constant_pool.iter() {
///     println!("{constant}");
/// }
/// ```
///
/// # Implementation Details
///
/// The iterator automatically skips the placeholder entry at index 0 and any placeholder
/// entries following long and double constants.
#[derive(Debug)]
pub struct ConstantPoolIterator<'a, 'b> {
    constant_pool: &'b ConstantPool<'a>,
    index: usize,
}

impl<'a, 'b> ConstantPoolIterator<'a, 'b> {
    /// Creates a new iterator over constants in a constant pool.
    ///
    /// This constructor creates an iterator that automatically skips placeholder entries in the
    /// constant pool, including the initial placeholder at index 0 and any placeholders following
    /// long and double constants.
    ///
    /// # Examples
    ///
    /// ```text
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.add_utf8("foo")?;
    /// constant_pool.add_long(42)?; // Takes two slots
    /// constant_pool.add_integer(3)?;
    ///
    /// // Create an iterator using new
    /// let mut itererator = constant_pool.iter();
    ///
    /// // The iterator will automatically skip placeholder entries
    /// assert_eq!(Some(&Constant::utf8("foo")), itererator.next());
    /// assert_eq!(Some(&Constant::Long(42)), itererator.next());
    /// assert_eq!(Some(&Constant::Integer(3)), itererator.next());
    /// assert_eq!(None, itererator.next());
    /// ```
    ///
    /// # Notes
    ///
    /// The iterator begins at index 1 rather than 0, as the constant pool uses 1-based indexing
    /// with a placeholder at index 0.
    pub fn new(constant_pool: &'b ConstantPool<'a>) -> Self {
        // index is 1-based; skip the first entry, which is a placeholder
        Self {
            constant_pool,
            index: 1,
        }
    }
}

impl<'a, 'b> Iterator for ConstantPoolIterator<'a, 'b> {
    type Item = &'b Constant<'a>;

    /// Returns the next constant in the iteration.
    ///
    /// This method advances the iterator and returns the next constant from the constant pool,
    /// automatically skipping any placeholder entries. It returns `None` when there are no more
    /// constants to iterate over.
    ///
    /// # Examples
    ///
    /// ```text
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.add_utf8("foo")?;
    /// constant_pool.add_long(42)?; // Long constants take two slots
    /// constant_pool.add_integer(3)?;
    ///
    /// let mut iterator = constant_pool.iter();
    ///
    /// // The first constant is the UTF-8 "Hello"
    /// assert_eq!(Some(&Constant::utf8("foo")), iterator.next());
    ///
    /// // The second constant is the Long value (the placeholder is skipped)
    /// assert_eq!(Some(&Constant::Long(42)), iterator.next());
    ///
    /// // The third constant is the Integer
    /// assert_eq!(Some(&Constant::Integer(3)), iterator.next());
    ///
    /// // No more constants
    /// assert_eq!(None, iterator.next());
    /// ```
    ///
    /// # Implementation Notes
    ///
    /// - Placeholder entries (at index 0 and after Long/Double constants) are automatically skipped
    /// - The iterator advances through the constant pool until it either finds a constant or
    ///   reaches the end of the pool
    fn next(&mut self) -> Option<Self::Item> {
        while let Some(entry) = self.constant_pool.constants.get(self.index) {
            match entry {
                ConstantEntry::Constant(constant) => {
                    self.index += 1;
                    return Some(constant);
                }
                ConstantEntry::Placeholder => {
                    self.index += 1;
                }
            }
        }
        None
    }
}

impl<'a, 'b> IntoIterator for &'b ConstantPool<'a> {
    type Item = &'b Constant<'a>;
    type IntoIter = ConstantPoolIterator<'a, 'b>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
