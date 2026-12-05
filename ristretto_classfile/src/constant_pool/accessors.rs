use super::ConstantPool;
use crate::Error::InvalidConstantPoolIndexType;
use crate::ReferenceKind;
use crate::constant::Constant;
use crate::error::Result;
use crate::java_string::{JavaStr, JavaString};
use std::borrow::Cow;

impl ConstantPool<'_> {
    /// Add a UTF-8 constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_utf8("Hello")?;
    /// assert_eq!(1, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.7>
    pub fn add_utf8<S: AsRef<str>>(&mut self, value: S) -> Result<u16> {
        let java_string = JavaString::from(value.as_ref());
        self.add(Constant::Utf8(Cow::Owned(java_string)))
    }

    /// Get a UTF-8 constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::utf8("Hello"));
    /// assert_eq!("Hello", constant_pool.try_get_utf8(1)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a UTF-8 constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.7>
    pub fn try_get_utf8(&self, index: u16) -> Result<&JavaStr> {
        match self.try_get(index)? {
            Constant::Utf8(value) => Ok(value.as_ref()),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add an integer constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_integer(42)?;
    /// assert_eq!(1, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.4>
    pub fn add_integer(&mut self, value: i32) -> Result<u16> {
        self.add(Constant::Integer(value))
    }

    /// Get an integer constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Integer(42));
    /// assert_eq!(&42, constant_pool.try_get_integer(1)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not an integer constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.4>
    pub fn try_get_integer(&self, index: u16) -> Result<&i32> {
        match self.try_get(index)? {
            Constant::Integer(value) => Ok(value),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a float constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_float(3.14)?;
    /// assert_eq!(1, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.4>
    pub fn add_float(&mut self, value: f32) -> Result<u16> {
        self.add(Constant::Float(value))
    }

    /// Get a float constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Float(3.14));
    /// assert_eq!(&3.14, constant_pool.try_get_float(1)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a float constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.4>
    pub fn try_get_float(&self, index: u16) -> Result<&f32> {
        match self.try_get(index)? {
            Constant::Float(value) => Ok(value),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a long constant to the pool.
    ///
    /// Note: Long constants take up two entries in the constant pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_long(42i64)?;
    /// assert_eq!(1, index);
    /// assert_eq!(2, constant_pool.len()); // Long takes two slots
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.5>
    pub fn add_long(&mut self, value: i64) -> Result<u16> {
        self.add(Constant::Long(value))
    }

    /// Get a long constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Long(42i64));
    /// assert_eq!(&42i64, constant_pool.try_get_long(1)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a long constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.5>
    pub fn try_get_long(&self, index: u16) -> Result<&i64> {
        match self.try_get(index)? {
            Constant::Long(value) => Ok(value),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a double constant to the pool.
    ///
    /// Note: Double constants take up two entries in the constant pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_double(3.14)?;
    /// assert_eq!(1, index);
    /// assert_eq!(2, constant_pool.len()); // Double takes two slots
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.5>
    pub fn add_double(&mut self, value: f64) -> Result<u16> {
        self.add(Constant::Double(value))
    }

    /// Get a double constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::Double(3.14));
    /// assert_eq!(&3.14, constant_pool.try_get_double(1)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a double constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.5>
    pub fn try_get_double(&self, index: u16) -> Result<&f64> {
        match self.try_get(index)? {
            Constant::Double(value) => Ok(value),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a class constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_class("java/lang/Object")?;
    /// assert_eq!(2, index); // Index 1 is the UTF-8 constant, 2 is the class
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.1>
    pub fn add_class<S: AsRef<str>>(&mut self, name: S) -> Result<u16> {
        let utf8_index = self.add_utf8(name)?;
        self.add(Constant::Class(utf8_index))
    }

    /// Get a class constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/Object")?;
    /// assert_eq!("java/lang/Object", constant_pool.try_get_class(class_index)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a class constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.1>
    pub fn try_get_class(&self, index: u16) -> Result<&JavaStr> {
        match self.try_get(index)? {
            Constant::Class(utf8_index) => self.try_get_utf8(*utf8_index),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a string constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_string("Hello, World!")?;
    /// assert_eq!(2, index); // Index 1 is the UTF-8 constant, 2 is the string
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.3>
    pub fn add_string<S: AsRef<str>>(&mut self, name: S) -> Result<u16> {
        let utf8_index = self.add_utf8(name)?;
        self.add(Constant::String(utf8_index))
    }

    /// Get a string constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let string_index = constant_pool.add_string("Hello, World!")?;
    /// assert_eq!("Hello, World!", constant_pool.try_get_string(string_index)?);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a string constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.3>
    pub fn try_get_string(&self, index: u16) -> Result<&JavaStr> {
        match self.try_get(index)? {
            Constant::String(value) => self.try_get_utf8(*value),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a field reference constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/System")?;
    /// let index = constant_pool.add_field_ref(class_index, "out", "Ljava/io/PrintStream;")?;
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.2>
    pub fn add_field_ref<S: AsRef<str>>(
        &mut self,
        class_index: u16,
        name: S,
        descriptor: S,
    ) -> Result<u16> {
        let name_and_type_index = self.add_name_and_type(name, descriptor)?;
        self.add(Constant::FieldRef {
            class_index,
            name_and_type_index,
        })
    }

    /// Get a field constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::FieldRef { class_index: 1, name_and_type_index: 2 });
    /// let (class_index, name_and_type_index) = constant_pool.try_get_field_ref(1)?;
    /// assert_eq!(&1u16, class_index);
    /// assert_eq!(&2u16, name_and_type_index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a field constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.2>
    pub fn try_get_field_ref(&self, index: u16) -> Result<(&u16, &u16)> {
        match self.try_get(index)? {
            Constant::FieldRef {
                class_index,
                name_and_type_index,
            } => Ok((class_index, name_and_type_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a method reference constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/io/PrintStream")?;
    /// let index = constant_pool.add_method_ref(class_index, "println", "(Ljava/lang/String;)V")?;
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.2>
    pub fn add_method_ref<S: AsRef<str>>(
        &mut self,
        class_index: u16,
        name: S,
        descriptor: S,
    ) -> Result<u16> {
        let name_and_type_index = self.add_name_and_type(name, descriptor)?;
        self.add(Constant::MethodRef {
            class_index,
            name_and_type_index,
        })
    }

    /// Get a method constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// constant_pool.push(Constant::MethodRef { class_index: 1, name_and_type_index: 2 });
    /// let (class_index, name_and_type_index) = constant_pool.try_get_method_ref(1)?;
    /// assert_eq!(&1u16, class_index);
    /// assert_eq!(&2u16, name_and_type_index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a method constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.2>
    pub fn try_get_method_ref(&self, index: u16) -> Result<(&u16, &u16)> {
        match self.try_get(index)? {
            Constant::MethodRef {
                class_index,
                name_and_type_index,
            } => Ok((class_index, name_and_type_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add an interface method reference constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/Comparable")?;
    /// let index = constant_pool.add_interface_method_ref(class_index, "compareTo", "(Ljava/lang/Object;)I")?;
    /// assert_eq!(6, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.2>
    pub fn add_interface_method_ref<S: AsRef<str>>(
        &mut self,
        class_index: u16,
        name: S,
        descriptor: S,
    ) -> Result<u16> {
        let name_and_type_index = self.add_name_and_type(name, descriptor)?;
        self.add(Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        })
    }

    /// Get an interface method constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/Comparable")?;
    /// let index = constant_pool.add_interface_method_ref(class_index, "compareTo", "(Ljava/lang/Object;)I")?;
    /// let (class_idx, name_and_type_idx) = constant_pool.try_get_interface_method_ref(index)?;
    /// assert_eq!(&class_index, class_idx);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not an interface method
    /// constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.2>
    pub fn try_get_interface_method_ref(&self, index: u16) -> Result<(&u16, &u16)> {
        match self.try_get(index)? {
            Constant::InterfaceMethodRef {
                class_index,
                name_and_type_index,
            } => Ok((class_index, name_and_type_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a name and type constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_name_and_type("field", "I")?;
    /// assert_eq!(3, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.6>
    pub fn add_name_and_type<S: AsRef<str>>(&mut self, name: S, descriptor: S) -> Result<u16> {
        let name_index = self.add_utf8(name)?;
        let descriptor_index = self.add_utf8(descriptor)?;
        self.add(Constant::NameAndType {
            name_index,
            descriptor_index,
        })
    }

    /// Get a name and type constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_name_and_type("field", "I")?;
    /// let (name_idx, descriptor_idx) = constant_pool.try_get_name_and_type(index)?;
    /// let name = constant_pool.try_get_utf8(*name_idx)?;
    /// assert_eq!("field", name);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a name and type
    /// constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.6>
    pub fn try_get_name_and_type(&self, index: u16) -> Result<(&u16, &u16)> {
        match self.try_get(index)? {
            Constant::NameAndType {
                name_index,
                descriptor_index,
            } => Ok((name_index, descriptor_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a method handle constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{ConstantPool, ReferenceKind};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/System")?;
    /// let field_index = constant_pool.add_field_ref(class_index, "out", "Ljava/io/PrintStream;")?;
    /// let index = constant_pool.add_method_handle(ReferenceKind::GetStatic, field_index)?;
    /// assert_eq!(7, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.8>
    pub fn add_method_handle(
        &mut self,
        reference_kind: ReferenceKind,
        reference_index: u16,
    ) -> Result<u16> {
        self.add(Constant::MethodHandle {
            reference_kind,
            reference_index,
        })
    }

    /// Get a method handle constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool, ReferenceKind};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let class_index = constant_pool.add_class("java/lang/System")?;
    /// let field_index = constant_pool.add_field_ref(class_index, "out", "Ljava/io/PrintStream;")?;
    /// let index = constant_pool.add_method_handle(ReferenceKind::GetStatic, field_index)?;
    /// let (reference_kind, ref_index) = constant_pool.try_get_method_handle(index)?;
    /// assert_eq!(&ReferenceKind::GetStatic, reference_kind);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a method handle
    /// constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.8>
    pub fn try_get_method_handle(&self, index: u16) -> Result<(&ReferenceKind, &u16)> {
        match self.try_get(index)? {
            Constant::MethodHandle {
                reference_kind,
                reference_index,
            } => Ok((reference_kind, reference_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a method type constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_method_type("(Ljava/lang/String;)V")?;
    /// assert_eq!(2, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.9>
    pub fn add_method_type<S: AsRef<str>>(&mut self, name: S) -> Result<u16> {
        let utf8_index = self.add_utf8(name)?;
        self.add(Constant::MethodType(utf8_index))
    }

    /// Get a method type constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_method_type("(Ljava/lang/String;)V")?;
    /// let descriptor_idx = constant_pool.try_get_method_type(index)?;
    /// let descriptor = constant_pool.try_get_utf8(*descriptor_idx)?;
    /// assert_eq!("(Ljava/lang/String;)V", descriptor);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a method type
    /// constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.9>
    pub fn try_get_method_type(&self, index: u16) -> Result<&u16> {
        match self.try_get(index)? {
            Constant::MethodType(descriptor_index) => Ok(descriptor_index),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a dynamic constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let bootstrap_method_attr_index = 1; // Would reference an actual bootstrap method in real usage
    /// let index = constant_pool.add_dynamic(bootstrap_method_attr_index, "value", "I")?;
    /// assert_eq!(4, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.10>
    pub fn add_dynamic<S: AsRef<str>>(
        &mut self,
        bootstrap_method_attr_index: u16,
        name: S,
        descriptor: S,
    ) -> Result<u16> {
        let name_and_type_index = self.add_name_and_type(name, descriptor)?;
        self.add(Constant::Dynamic {
            bootstrap_method_attr_index,
            name_and_type_index,
        })
    }

    /// Get a dynamic constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let bootstrap_method_attr_index = 1; // Would reference an actual bootstrap method in real usage
    /// let index = constant_pool.add_dynamic(bootstrap_method_attr_index, "value", "I")?;
    /// let (bootstrap_idx, name_and_type_idx) = constant_pool.try_get_dynamic(index)?;
    /// assert_eq!(&bootstrap_method_attr_index, bootstrap_idx);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a dynamic constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.10>
    pub fn try_get_dynamic(&self, index: u16) -> Result<(&u16, &u16)> {
        match self.try_get(index)? {
            Constant::Dynamic {
                bootstrap_method_attr_index,
                name_and_type_index,
            } => Ok((bootstrap_method_attr_index, name_and_type_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a invoke dynamic constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let bootstrap_method_attr_index = 1; // Would reference an actual bootstrap method in real usage
    /// let index = constant_pool.add_invoke_dynamic(bootstrap_method_attr_index, "apply", "()Ljava/util/function/Function;")?;
    /// assert_eq!(4, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.10>
    pub fn add_invoke_dynamic<S: AsRef<str>>(
        &mut self,
        bootstrap_method_attr_index: u16,
        name: S,
        descriptor: S,
    ) -> Result<u16> {
        let name_and_type_index = self.add_name_and_type(name, descriptor)?;
        self.add(Constant::InvokeDynamic {
            bootstrap_method_attr_index,
            name_and_type_index,
        })
    }

    /// Get an invoke dynamic constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let bootstrap_method_attr_index = 1; // Would reference an actual bootstrap method in real usage
    /// let index = constant_pool.add_invoke_dynamic(bootstrap_method_attr_index, "apply", "()Ljava/util/function/Function;")?;
    /// let (bootstrap_idx, name_and_type_idx) = constant_pool.try_get_invoke_dynamic(index)?;
    /// assert_eq!(&bootstrap_method_attr_index, bootstrap_idx);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not an invoke
    /// dynamic constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.10>
    pub fn try_get_invoke_dynamic(&self, index: u16) -> Result<(&u16, &u16)> {
        match self.try_get(index)? {
            Constant::InvokeDynamic {
                bootstrap_method_attr_index,
                name_and_type_index,
            } => Ok((bootstrap_method_attr_index, name_and_type_index)),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a module constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_module("java.base")?;
    /// assert_eq!(2, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.11>
    pub fn add_module<S: AsRef<str>>(&mut self, name: S) -> Result<u16> {
        let utf8_index = self.add_utf8(name)?;
        self.add(Constant::Module(utf8_index))
    }

    /// Get a module constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_module("java.base")?;
    /// let module_name = constant_pool.try_get_module(index)?;
    /// assert_eq!("java.base", module_name);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a module constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.11>
    pub fn try_get_module(&self, index: u16) -> Result<&JavaStr> {
        match self.try_get(index)? {
            Constant::Module(name_index) => self.try_get_utf8(*name_index),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }

    /// Add a package constant to the pool.
    ///
    /// # Errors
    ///
    /// If there are more than 65,534 constants in the pool.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::ConstantPool;
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_package("java/lang")?;
    /// assert_eq!(2, index);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.12>
    pub fn add_package<S: AsRef<str>>(&mut self, name: S) -> Result<u16> {
        let utf8_index = self.add_utf8(name)?;
        self.add(Constant::Package(utf8_index))
    }

    /// Get a package constant from the pool by index; indexes are 1-based.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{Constant, ConstantPool};
    ///
    /// let mut constant_pool = ConstantPool::new();
    /// let index = constant_pool.add_package("java/lang")?;
    /// let package_name = constant_pool.try_get_package(index)?;
    /// assert_eq!("java/lang", package_name);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the index is out of bounds or the constant is not a package constant.
    ///
    /// # References
    ///
    /// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.4.12>
    pub fn try_get_package(&self, index: u16) -> Result<&JavaStr> {
        match self.try_get(index)? {
            Constant::Package(name_index) => self.try_get_utf8(*name_index),
            _ => Err(InvalidConstantPoolIndexType(index)),
        }
    }
}
