use super::{ConstantEntry, ConstantPool};
use crate::Error::InvalidConstantPoolIndexType;
use crate::constant::Constant;
use crate::error::Result;
use std::fmt;

impl ConstantPool<'_> {
    /// Get a formatted string constant from the pool by index; indexes are 1-based.
    ///
    /// Returns a human-readable string representation of the constant at the given index.
    /// This is useful for debugging and displaying constant pool entries.
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/Object")?;
    /// let formatted = constant_pool.try_get_formatted_string(class_index)?;
    /// assert_eq!("Class java/lang/Object", formatted);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    pub fn try_get_formatted_string(&self, index: u16) -> Result<String> {
        let value = match self.try_get(index)? {
            Constant::Utf8(value) => value.to_string(),
            Constant::Integer(integer) => integer.to_string(),
            Constant::Float(float) => float.to_string(),
            Constant::Long(long) => long.to_string(),
            Constant::Double(double) => double.to_string(),
            Constant::Class(utf8_index) => {
                ["Class ", &self.try_get_utf8(*utf8_index)?.to_str_lossy()].concat()
            }
            Constant::String(utf8_index) => {
                ["String ", &self.try_get_utf8(*utf8_index)?.to_str_lossy()].concat()
            }
            Constant::FieldRef {
                class_index,
                name_and_type_index,
            } => {
                let (name_index, _descriptor_index) =
                    self.try_get_name_and_type(*name_and_type_index)?;
                let class_name = self.try_get_class(*class_index)?.to_str_lossy();
                let field_name = self.try_get_utf8(*name_index)?.to_str_lossy();
                ["Field ", &class_name, ".", &field_name].concat()
            }
            Constant::MethodRef {
                class_index,
                name_and_type_index,
            } => {
                let class_name = self.try_get_class(*class_index)?.to_str_lossy();
                let (name_index, descriptor_index) =
                    self.try_get_name_and_type(*name_and_type_index)?;
                let name = self.try_get_utf8(*name_index)?.to_str_lossy();
                let descriptor = self.try_get_utf8(*descriptor_index)?.to_str_lossy();
                ["Method ", &class_name, ".", &name, &descriptor].concat()
            }
            Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            } => {
                let class_name = self.try_get_class(*class_index)?.to_str_lossy();
                let (name_index, descriptor_index) =
                    self.try_get_name_and_type(*name_and_type_index)?;
                let name = self.try_get_utf8(*name_index)?.to_str_lossy();
                let descriptor = self.try_get_utf8(*descriptor_index)?.to_str_lossy();
                ["Interface method ", &class_name, ".", &name, &descriptor].concat()
            }
            Constant::NameAndType {
                name_index,
                descriptor_index,
            } => {
                let name = self.try_get_utf8(*name_index)?.to_str_lossy();
                let descriptor = self.try_get_utf8(*descriptor_index)?.to_str_lossy();
                ["Name ", &name, ", Descriptor ", &descriptor].concat()
            }
            Constant::MethodHandle {
                reference_kind,
                reference_index,
            } => {
                if !matches!(
                    self.try_get(*reference_index)?,
                    Constant::FieldRef { .. }
                        | Constant::MethodRef { .. }
                        | Constant::InterfaceMethodRef { .. }
                ) {
                    return Err(InvalidConstantPoolIndexType(*reference_index));
                }
                let reference = self.try_get_formatted_string(*reference_index)?;
                format!("Method handle {reference_kind} {reference}")
            }
            Constant::MethodType(utf8_index) => {
                let method_descriptor = self.try_get_utf8(*utf8_index)?;
                ["Method type ", &method_descriptor.to_str_lossy()].concat()
            }
            Constant::Dynamic {
                bootstrap_method_attr_index,
                name_and_type_index,
            } => {
                let (name_index, descriptor_index) =
                    self.try_get_name_and_type(*name_and_type_index)?;
                let name = self.try_get_utf8(*name_index)?;
                let descriptor = self.try_get_utf8(*descriptor_index)?;
                format!("Dynamic #{bootstrap_method_attr_index}:{name}:{descriptor}")
            }
            Constant::InvokeDynamic {
                bootstrap_method_attr_index,
                name_and_type_index,
            } => {
                let (name_index, descriptor_index) =
                    self.try_get_name_and_type(*name_and_type_index)?;
                let name = self.try_get_utf8(*name_index)?;
                let descriptor = self.try_get_utf8(*descriptor_index)?;
                format!("InvokeDynamic #{bootstrap_method_attr_index}:{name}:{descriptor}")
            }
            Constant::Module(name_index) => {
                ["Module ", &self.try_get_utf8(*name_index)?.to_str_lossy()].concat()
            }
            Constant::Package(name_index) => {
                ["Package ", &self.try_get_utf8(*name_index)?.to_str_lossy()].concat()
            }
        };
        Ok(value)
    }
}

impl fmt::Display for ConstantEntry<'_> {
    /// Implements the `Display` trait for `ConstantEntry` to provide a string representation.
    ///
    /// This implementation formats a `ConstantEntry` as follows:
    /// - For a `Constant` entry, delegates to the `Display` implementation of the inner `Constant`
    /// - For a `Placeholder` entry, produces an empty string
    ///
    /// # Examples
    ///
    /// ```text
    /// use ristretto_classfile::{Constant, ConstantPool};
    /// use std::fmt::Write;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    /// constant_pool.push(Constant::Long(123_456_789));
    ///
    /// for entry in constant_pool.iter() {
    ///     println!("{entry}");
    /// }
    ///
    /// // The output will look like:
    /// // Integer 42
    /// // Long 123456789
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4>
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConstantEntry::Constant(constant) => write!(f, "{constant}"),
            ConstantEntry::Placeholder => Ok(()),
        }
    }
}

impl fmt::Display for ConstantPool<'_> {
    /// Formats the `ConstantPool` for display.
    ///
    /// Produces a human-readable string representation of the constant pool, displaying each
    /// constant with its index and formatted value. The output is formatted as a table with the
    /// following columns:
    /// - Index number (prefixed with #)
    /// - Constant type
    /// - Constant value
    ///
    /// Placeholder entries are skipped in the output.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.add_utf8("Hello, World!")?;
    /// constant_pool.add_class("java/lang/Object")?;
    /// constant_pool.add_string("test")?;
    ///
    /// // When printed, the output looks like:
    /// //    #1 = Utf8             Hello, World!
    /// //    #2 = Utf8             java/lang/Object
    /// //    #3 = Class            java/lang/Object
    /// //    #4 = Utf8             test
    /// //    #5 = String           test
    /// println!("{}", constant_pool);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // skip the first entry, which is a placeholder
        for (index, constant_entry) in self.constants.iter().skip(1).enumerate() {
            match constant_entry {
                ConstantEntry::Constant(constant) => {
                    let index = index + 1;
                    let value = constant.to_string();
                    let (name, value) = value.split_once(' ').unwrap_or_default();
                    writeln!(f, "{:>5} = {name:<18} {value}", format!("#{index}"))?;
                }
                ConstantEntry::Placeholder => {}
            }
        }
        Ok(())
    }
}
