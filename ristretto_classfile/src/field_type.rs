use crate::Error::{InvalidFieldTypeCode, InvalidFieldTypeDescriptor, InvalidMethodDescriptor};
use crate::base_type::BaseType;
use crate::error::Result;
use crate::java_string::{JavaStr, JavaString};
use std::fmt::{self, Write};

/// Represents a Java field type descriptor as defined in the JVM specification.
///
/// A `FieldType` can be:
/// - A base type (primitive Java types like `int`, `boolean`, etc.)
/// - An object type (class or interface)
/// - An array type (arrays of any other field type)
///
/// This enum is used to represent Java type signatures in classfile structures such as field
/// descriptors, method descriptors, and signatures.
///
/// # Examples
///
/// Creating different types of field descriptors:
///
/// ```rust
/// use ristretto_classfile::{BaseType, FieldType, JavaString};
///
/// // Create a primitive type (int)
/// let int_type = FieldType::Base(BaseType::Int);
/// assert_eq!(int_type.descriptor(), "I");
/// assert_eq!(int_type.to_string(), "int");
///
/// // Create an object type (String)
/// let string_type = FieldType::Object(JavaString::from("java/lang/String"));
/// assert_eq!(string_type.descriptor(), "Ljava/lang/String;");
/// assert_eq!(string_type.to_string(), "java/lang/String");
///
/// // Create an array type (int[])
/// let int_array = FieldType::Array(Box::new(FieldType::Base(BaseType::Int)));
/// assert_eq!(int_array.descriptor(), "[I");
/// assert_eq!(int_array.to_string(), "int[]");
///
/// // Create a multidimensional array (String[][])
/// let string_2d_array = FieldType::Array(Box::new(
///     FieldType::Array(Box::new(
///         FieldType::Object(JavaString::from("java/lang/String"))
///     ))
/// ));
/// assert_eq!(string_2d_array.descriptor(), "[[Ljava/lang/String;");
/// assert_eq!(string_2d_array.to_string(), "java/lang/String[][]");
/// ```
///
/// Parsing a field type from a descriptor:
///
/// ```rust
/// use ristretto_classfile::{BaseType, FieldType, JavaString};
///
/// // Parse a field descriptor
/// let field_type = FieldType::parse(&"Ljava/lang/Object;".to_string())?;
/// assert_eq!(field_type, FieldType::Object(JavaString::from("java/lang/Object")));
///
/// // Parse an array descriptor
/// let array_type = FieldType::parse(&"[[Z".to_string())?;
/// let expected = FieldType::Array(Box::new(
///     FieldType::Array(Box::new(
///         FieldType::Base(BaseType::Boolean)
///     ))
/// ));
/// assert_eq!(array_type, expected);
/// # Ok::<(), ristretto_classfile::Error>(())
/// ```
///
/// Parsing a method descriptor:
///
/// ```rust
/// use ristretto_classfile::{BaseType, FieldType, JavaStr, JavaString};
///
/// // Parse a method descriptor: String toString()
/// let descriptor = JavaStr::try_from_str("()Ljava/lang/String;")?;
/// let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
/// assert!(params.is_empty());
/// assert_eq!(ret, Some(FieldType::Object(JavaString::from("java/lang/String"))));
///
/// // Parse a more complex method: static int compare(Object o1, Object o2)
/// let descriptor = JavaStr::try_from_str("(Ljava/lang/Object;Ljava/lang/Object;)I")?;
/// let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
/// assert_eq!(params.len(), 2);
/// assert_eq!(params[0], FieldType::Object(JavaString::from("java/lang/Object")));
/// assert_eq!(params[1], FieldType::Object(JavaString::from("java/lang/Object")));
/// assert_eq!(ret, Some(FieldType::Base(BaseType::Int)));
/// # Ok::<(), ristretto_classfile::Error>(())
/// ```
///
/// # References
///
/// See: <https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.3.2>
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FieldType {
    Base(BaseType),
    Object(JavaString),
    Array(Box<Self>),
}

/// Descriptor facts needed by verification without allocating owned type trees.
#[derive(Debug)]
pub(crate) struct MethodDescriptorInfo {
    pub parameter_slots: u16,
    pub return_slots: u8,
    pub returns_void: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ParsedField<'a> {
    pub(crate) dimensions: usize,
    pub(crate) base: ParsedBase<'a>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ParsedBase<'a> {
    Primitive(BaseType),
    Object(&'a [u8]),
}

impl ParsedField<'_> {
    #[inline]
    pub(crate) fn is_category2(&self) -> bool {
        self.dimensions == 0
            && matches!(
                self.base,
                ParsedBase::Primitive(BaseType::Long | BaseType::Double)
            )
    }

    pub(crate) fn slot_count(&self) -> u16 {
        if self.is_category2() { 2 } else { 1 }
    }

    fn into_field_type(self) -> FieldType {
        let mut field_type = match self.base {
            ParsedBase::Primitive(base) => FieldType::Base(base),
            ParsedBase::Object(bytes) => {
                let name = match JavaStr::from_mutf8(bytes) {
                    Ok(java_str) => java_str.to_java_string(),
                    Err(_) => JavaString::from(String::from_utf8_lossy(bytes).as_ref()),
                };
                FieldType::Object(name)
            }
        };
        for _ in 0..self.dimensions {
            field_type = FieldType::Array(Box::new(field_type));
        }
        field_type
    }
}

impl FieldType {
    /// Return the code for the `FieldType`.
    ///
    /// Returns a character that represents the type in JVM field descriptors:
    /// - For base types, returns the type code (e.g., 'I' for int)
    /// - For object types, returns 'L'
    /// - For array types, returns '['
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{BaseType, FieldType, JavaString};
    ///
    /// let int_type = FieldType::Base(BaseType::Int);
    /// assert_eq!(int_type.code(), 'I');
    ///
    /// let object_type = FieldType::Object(JavaString::from("java/lang/String"));
    /// assert_eq!(object_type.code(), 'L');
    ///
    /// let array_type = FieldType::Array(Box::new(FieldType::Base(BaseType::Int)));
    /// assert_eq!(array_type.code(), '[');
    /// ```
    #[must_use]
    pub fn code(&self) -> char {
        match self {
            Self::Base(base_type) => base_type.code(),
            Self::Object(..) => 'L',
            Self::Array(..) => '[',
        }
    }

    /// Return the class name for the `FieldType`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{BaseType, FieldType, JavaString};
    ///
    /// let int_type = FieldType::Base(BaseType::Int);
    /// assert_eq!(int_type.class_name(), "int");
    ///
    /// let object_type = FieldType::Object(JavaString::from("java/lang/String"));
    /// assert_eq!(object_type.class_name(), "java/lang/String");
    ///
    /// let array_type = FieldType::Array(Box::new(FieldType::Base(BaseType::Int)));
    /// assert_eq!(array_type.class_name(), "[I");
    ///
    /// let object_array_type = FieldType::Array(Box::new(FieldType::Object(JavaString::from("java/lang/String"))));
    /// assert_eq!(object_array_type.class_name(), "[Ljava/lang/String;");
    /// ```
    #[must_use]
    pub fn class_name(&self) -> String {
        match self {
            Self::Base(base_type) => base_type.class_name().to_string(),
            Self::Object(class_name) => class_name.to_rust_string(),
            Self::Array(_) => self.descriptor(),
        }
    }

    /// Return the descriptor for the `FieldType`.
    ///
    /// The descriptor is a string representation used in the JVM to identify types:
    /// - Base types use a single character (e.g., 'I' for int)
    /// - Object types use the format "L`<className>`;"
    /// - Array types use "[" followed by the component type descriptor
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{BaseType, FieldType, JavaString};
    ///
    /// let int_type = FieldType::Base(BaseType::Int);
    /// assert_eq!(int_type.descriptor(), "I");
    ///
    /// let object_type = FieldType::Object(JavaString::from("java/lang/String"));
    /// assert_eq!(object_type.descriptor(), "Ljava/lang/String;");
    ///
    /// let array_type = FieldType::Array(Box::new(FieldType::Base(BaseType::Int)));
    /// assert_eq!(array_type.descriptor(), "[I");
    ///
    /// let multi_array_type = FieldType::Array(Box::new(
    ///     FieldType::Array(Box::new(FieldType::Base(BaseType::Int)))
    /// ));
    /// assert_eq!(multi_array_type.descriptor(), "[[I");
    /// ```
    #[must_use]
    pub fn descriptor(&self) -> String {
        let mut descriptor = String::with_capacity(self.descriptor_capacity());
        self.append_descriptor(&mut descriptor);
        descriptor
    }

    fn descriptor_capacity(&self) -> usize {
        match self {
            Self::Base(_) => 1,
            Self::Object(name) => name.len() + 2,
            Self::Array(component) => component.descriptor_capacity() + 1,
        }
    }

    fn append_descriptor(&self, output: &mut String) {
        match self {
            Self::Base(base) => output.push(base.code()),
            Self::Object(name) => {
                // Formatting Java strings streams decoded characters into the same buffer.
                let _ = write!(output, "L{name};");
            }
            Self::Array(component) => {
                output.push('[');
                component.append_descriptor(output);
            }
        }
    }

    /// Returns the number of operand-stack / local-variable slots a value of
    /// this type occupies, per [JVMS §2.6.1] and [JVMS §2.6.2].
    ///
    /// `long` and `double` are category 2 values and occupy two slots; every
    /// other field type (including object and array references) is a category
    /// 1 value and occupies a single slot.
    ///
    /// [JVMS §2.6.1]: https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.6.1
    /// [JVMS §2.6.2]: https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.6.2
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{BaseType, FieldType, JavaString};
    ///
    /// assert_eq!(FieldType::Base(BaseType::Int).slot_count(), 1);
    /// assert_eq!(FieldType::Base(BaseType::Long).slot_count(), 2);
    /// assert_eq!(FieldType::Base(BaseType::Double).slot_count(), 2);
    /// assert_eq!(
    ///     FieldType::Object(JavaString::from("java/lang/Object")).slot_count(),
    ///     1
    /// );
    /// assert_eq!(
    ///     FieldType::Array(Box::new(FieldType::Base(BaseType::Long))).slot_count(),
    ///     1
    /// );
    /// ```
    #[must_use]
    pub const fn slot_count(&self) -> u8 {
        match self {
            Self::Base(BaseType::Long | BaseType::Double) => 2,
            _ => 1,
        }
    }

    /// Parse a field descriptor string and return the corresponding `FieldType`.
    ///
    /// # Errors
    ///
    /// - Returns an error if the code is invalid.
    /// - Returns an error if the descriptor is invalid.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{BaseType, FieldType, JavaString};
    ///
    /// // Parse a base type
    /// let int_type = FieldType::parse(&"I".to_string())?;
    /// assert_eq!(int_type, FieldType::Base(BaseType::Int));
    ///
    /// // Parse an object type
    /// let object_type = FieldType::parse(&"Ljava/lang/String;".to_string())?;
    /// assert_eq!(object_type, FieldType::Object(JavaString::from("java/lang/String")));
    ///
    /// // Parse an array type
    /// let array_type = FieldType::parse(&"[I".to_string())?;
    /// assert_eq!(array_type, FieldType::Array(Box::new(FieldType::Base(BaseType::Int))));
    ///
    /// // Parse a multi-dimensional array
    /// let multi_array = FieldType::parse(&"[[Ljava/lang/Object;".to_string())?;
    /// assert_eq!(
    ///     multi_array,
    ///     FieldType::Array(Box::new(
    ///         FieldType::Array(Box::new(FieldType::Object(JavaString::from("java/lang/Object"))))
    ///     ))
    /// );
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    pub fn parse(descriptor: &str) -> Result<Self> {
        Self::parse_bytes(descriptor.as_bytes(), descriptor)
    }

    /// Parse a field type descriptor from a `&JavaStr` (MUTF-8 bytes).
    ///
    /// This avoids the overhead of converting MUTF-8 to UTF-8 before parsing,
    /// since field type descriptors only use ASCII characters for type codes
    /// and delimiters (`L`, `[`, `;`, `B`, `C`, etc.).
    ///
    /// # Errors
    /// Returns an error if the descriptor is invalid.
    pub fn parse_java_str(descriptor: &JavaStr) -> Result<Self> {
        Self::parse_bytes(descriptor.as_bytes(), descriptor)
    }

    /// Validates a field descriptor in MUTF-8 bytes without allocating a [`FieldType`].
    ///
    /// # Errors
    /// Returns an error if the descriptor is invalid.
    pub fn validate_descriptor(descriptor: &JavaStr) -> Result<()> {
        let _ = Self::parse_field_descriptor_borrowed(descriptor)?;
        Ok(())
    }

    /// Returns `true` if `self` matches the raw JVM field descriptor bytes (e.g. `b"I"`,
    /// `b"Ljava/lang/String;"`, `b"[B"`) without allocating.
    #[inline]
    #[must_use]
    pub fn matches_descriptor(&self, descriptor: &[u8]) -> bool {
        match self {
            Self::Base(base) => {
                matches!(descriptor, [code] if u32::from(*code) == u32::from(base.code()))
            }
            Self::Object(name) => {
                matches!(descriptor, [b'L', inner @ .., b';'] if inner == name.as_bytes())
            }
            Self::Array(component) => {
                matches!(descriptor, [b'[', rest @ ..] if component.matches_descriptor(rest))
            }
        }
    }

    /// Internal byte-level field type parser shared by `parse` and `parse_java_str`.
    fn parse_bytes(bytes: &[u8], display_desc: impl fmt::Display) -> Result<Self> {
        // Primitive fields need neither the array/object parser nor a trailing-byte check.
        if let [code] = bytes
            && !matches!(code, b'L' | b'[')
        {
            return BaseType::parse(char::from(*code))
                .map(FieldType::Base)
                .map_err(|_| InvalidFieldTypeCode(char::from(*code)));
        }
        let (field_type, consumed) =
            Self::parse_field_type_bytes(bytes, &display_desc).map_err(|error| match error {
                crate::Error::InvalidBaseTypeCode(code) => InvalidFieldTypeCode(code),
                other => other,
            })?;
        if consumed != bytes.len() {
            return Err(InvalidFieldTypeDescriptor(display_desc.to_string()));
        }
        Ok(field_type)
    }

    /// Parse the method descriptor. The descriptor is a string representing the method signature.
    /// The descriptor has the following format:
    ///
    /// ```text
    /// MethodDescriptor:
    ///     ( ParameterDescriptor* ) ReturnDescriptor
    ///
    /// ParameterDescriptor:
    ///     FieldType
    ///
    /// ReturnDescriptor:
    ///     FieldType
    ///     V  // represents void
    /// ```
    ///
    /// The method returns a tuple containing:
    /// - A vector of `FieldType` representing the parameter types
    /// - An optional `FieldType` representing the return type (None for void)
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::{BaseType, FieldType, JavaStr, JavaString};
    ///
    /// // Parse a method with no parameters that returns void: void methodName()
    /// let descriptor = JavaStr::try_from_str("()V")?;
    /// let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
    /// assert!(params.is_empty());
    /// assert_eq!(ret, None);
    ///
    /// // Parse a method with an int parameter that returns boolean: boolean methodName(int)
    /// let descriptor = JavaStr::try_from_str("(I)Z")?;
    /// let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
    /// assert_eq!(params.len(), 1);
    /// assert_eq!(params[0], FieldType::Base(BaseType::Int));
    /// assert_eq!(ret, Some(FieldType::Base(BaseType::Boolean)));
    ///
    /// // Parse a method with String and int parameters that returns String: String methodName(String, int)
    /// let descriptor = JavaStr::try_from_str("(Ljava/lang/String;I)Ljava/lang/String;")?;
    /// let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
    /// assert_eq!(params.len(), 2);
    /// assert_eq!(params[0], FieldType::Object(JavaString::from("java/lang/String")));
    /// assert_eq!(params[1], FieldType::Base(BaseType::Int));
    /// assert_eq!(ret, Some(FieldType::Object(JavaString::from("java/lang/String"))));
    ///
    /// // Parse a method with array parameter and return type: int[] methodName(boolean[])
    /// let descriptor = JavaStr::try_from_str("([Z)[I")?;
    /// let (params, ret) = FieldType::parse_method_descriptor(descriptor)?;
    /// assert_eq!(params.len(), 1);
    /// assert_eq!(params[0], FieldType::Array(Box::new(FieldType::Base(BaseType::Boolean))));
    /// assert_eq!(ret, Some(FieldType::Array(Box::new(FieldType::Base(BaseType::Int)))));
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    /// - Returns `InvalidMethodDescriptor` if the descriptor format is invalid
    /// - Returns other errors if field types cannot be parsed
    pub fn parse_method_descriptor(descriptor: &JavaStr) -> Result<(Vec<Self>, Option<Self>)> {
        Self::parse_method_descriptor_bytes(descriptor.as_bytes(), descriptor)
    }

    /// Validate a method descriptor using the exact same grammar as [`Self::parse_method_descriptor`]
    /// without allocating parameter vectors or class name strings.
    ///
    /// # Errors
    /// - Returns `InvalidMethodDescriptor` if the descriptor format is invalid.
    pub fn validate_method_descriptor(descriptor: &JavaStr) -> Result<()> {
        let _ = Self::scan_method_descriptor(descriptor.as_bytes(), descriptor, |_| {})?;
        Ok(())
    }

    /// Validate a method descriptor and count slots using the same grammar as the owned parser.
    pub(crate) fn method_descriptor_info(descriptor: &JavaStr) -> Result<MethodDescriptorInfo> {
        let (parameter_slots, return_type) =
            Self::scan_method_descriptor(descriptor.as_bytes(), descriptor, |_| {})?;
        let return_slots = match &return_type {
            None => 0,
            Some(field) if field.is_category2() => 2,
            Some(_) => 1,
        };
        Ok(MethodDescriptorInfo {
            parameter_slots,
            return_slots,
            returns_void: return_type.is_none(),
        })
    }

    /// Zero-allocation borrowed field descriptor parser using the exact same grammar as
    /// [`Self::parse_java_str`].
    pub(crate) fn parse_field_descriptor_borrowed(descriptor: &JavaStr) -> Result<ParsedField<'_>> {
        let bytes = descriptor.as_bytes();
        if let [code] = bytes
            && !matches!(code, b'L' | b'[')
        {
            let base = BaseType::parse(char::from(*code))
                .map_err(|_| InvalidFieldTypeCode(char::from(*code)))?;
            return Ok(ParsedField {
                dimensions: 0,
                base: ParsedBase::Primitive(base),
            });
        }
        let (field, consumed) =
            Self::parse_field_descriptor(bytes, descriptor).map_err(|error| match error {
                crate::Error::InvalidBaseTypeCode(code) => InvalidFieldTypeCode(code),
                other => other,
            })?;
        if consumed != bytes.len() {
            return Err(InvalidFieldTypeDescriptor(descriptor.to_string()));
        }
        Ok(field)
    }

    /// Zero-allocation borrowed method descriptor scanner using the exact same grammar as
    /// [`Self::parse_method_descriptor`].
    pub(crate) fn scan_method_descriptor_borrowed<'a>(
        descriptor: &'a JavaStr,
        parameter: impl FnMut(ParsedField<'a>),
    ) -> Result<(u16, Option<ParsedField<'a>>)> {
        Self::scan_method_descriptor(descriptor.as_bytes(), descriptor, parameter)
    }

    /// Internal byte-level method descriptor parser.
    fn parse_method_descriptor_bytes(
        bytes: &[u8],
        display_desc: impl fmt::Display + Copy,
    ) -> Result<(Vec<Self>, Option<Self>)> {
        let mut parameters = Vec::new();
        let (_, return_type) = Self::scan_method_descriptor(bytes, display_desc, |field| {
            parameters.push(field.into_field_type());
        })?;
        Ok((parameters, return_type.map(ParsedField::into_field_type)))
    }

    fn scan_method_descriptor<'a>(
        bytes: &'a [u8],
        display_desc: impl fmt::Display + Copy,
        mut parameter: impl FnMut(ParsedField<'a>),
    ) -> Result<(u16, Option<ParsedField<'a>>)> {
        if bytes.first().copied() != Some(b'(') {
            return Err(InvalidMethodDescriptor(display_desc.to_string()));
        }
        let mut slots = 0u16;
        let mut pos = 1;
        while bytes.get(pos).copied() != Some(b')') {
            let field_bytes = bytes
                .get(pos..)
                .ok_or_else(|| InvalidMethodDescriptor(display_desc.to_string()))?;
            let (field_type, consumed) = Self::parse_field_descriptor(field_bytes, display_desc)
                .map_err(|_| InvalidMethodDescriptor(display_desc.to_string()))?;
            slots += field_type.slot_count();
            if slots > 255 {
                return Err(InvalidMethodDescriptor(display_desc.to_string()));
            }
            parameter(field_type);
            pos += consumed;
        }
        pos += 1;
        let return_type = match bytes.get(pos).copied() {
            Some(b'V') => {
                pos += 1;
                None
            }
            Some(_) => {
                let field_bytes = bytes
                    .get(pos..)
                    .ok_or_else(|| InvalidMethodDescriptor(display_desc.to_string()))?;
                let (field_type, consumed) =
                    Self::parse_field_descriptor(field_bytes, display_desc)
                        .map_err(|_| InvalidMethodDescriptor(display_desc.to_string()))?;
                pos += consumed;
                Some(field_type)
            }
            None => return Err(InvalidMethodDescriptor(display_desc.to_string())),
        };
        if pos != bytes.len() {
            return Err(InvalidMethodDescriptor(display_desc.to_string()));
        }
        Ok((slots, return_type))
    }

    /// Parse a single field type from a byte slice, returning the type and bytes consumed.
    fn parse_field_type_bytes(
        bytes: &[u8],
        display_desc: impl fmt::Display,
    ) -> Result<(Self, usize)> {
        let (field, consumed) = Self::parse_field_descriptor(bytes, display_desc)?;
        Ok((field.into_field_type(), consumed))
    }

    fn parse_field_descriptor(
        bytes: &[u8],
        display_desc: impl fmt::Display,
    ) -> Result<(ParsedField<'_>, usize)> {
        // Count dimensions before parsing the element to bound allocation and
        // avoid recursive descent on malformed, deeply nested array descriptors.
        let dimensions = bytes.iter().take_while(|&&b| b == b'[').count();
        if dimensions > 255 {
            return Err(InvalidFieldTypeDescriptor(display_desc.to_string()));
        }
        let element = bytes.get(dimensions..).unwrap_or_default();
        let (base, consumed) = match element.first().copied() {
            Some(b'L') => {
                // Find the terminator and validate internal-name components in one pass.
                let mut component_empty = true;
                let mut end = None;
                for (index, &byte) in element.iter().enumerate().skip(1) {
                    match byte {
                        b';' => {
                            if !component_empty {
                                end = Some(index);
                            }
                            break;
                        }
                        b'.' | b'[' => break,
                        b'/' if component_empty => break,
                        b'/' => component_empty = true,
                        _ => component_empty = false,
                    }
                }
                let end =
                    end.ok_or_else(|| InvalidFieldTypeDescriptor(display_desc.to_string()))?;
                let class_bytes = element
                    .get(1..end)
                    .ok_or_else(|| InvalidFieldTypeDescriptor(display_desc.to_string()))?;
                (ParsedBase::Object(class_bytes), end + 1)
            }
            Some(code) => (ParsedBase::Primitive(BaseType::parse(code as char)?), 1),
            None => return Err(InvalidFieldTypeDescriptor(display_desc.to_string())),
        };
        Ok((ParsedField { dimensions, base }, dimensions + consumed))
    }
}

impl fmt::Display for FieldType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Base(base_type) => write!(f, "{}", base_type.class_name()),
            Self::Object(class_name) => write!(f, "{class_name}"),
            Self::Array(component_type) => write!(f, "{component_type}[]"),
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn method_descriptor_info_checks_slots_and_complete_grammar() -> Result<()> {
        for (descriptor, slots, returns_void) in [
            ("()V", 0, true),
            ("(JD[I[[DLjava/lang/String;)V", 7, true),
            ("([J)J", 1, false),
            ("(L雪/😀;)Ljava/lang/Object;", 1, false),
        ] {
            let descriptor = JavaString::from(descriptor);
            let info = FieldType::method_descriptor_info(&descriptor)?;
            assert_eq!(slots, info.parameter_slots);
            assert_eq!(returns_void, info.returns_void);
        }
        for descriptor in ["(V)V", "(L;)V", "(Lfoo//Bar;)V", "([)V", "()VV", "()", "I"] {
            assert!(FieldType::method_descriptor_info(&JavaString::from(descriptor)).is_err());
        }
        let maximum = JavaString::from(["(", &"I".repeat(255), ")V"].concat());
        assert_eq!(
            255,
            FieldType::method_descriptor_info(&maximum)?.parameter_slots
        );
        let excessive = JavaString::from(["(", &"J".repeat(128), ")V"].concat());
        assert!(FieldType::method_descriptor_info(&excessive).is_err());
        let excessive_rank = JavaString::from(["(", &"[".repeat(256), "I)V"].concat());
        assert!(FieldType::method_descriptor_info(&excessive_rank).is_err());
        Ok(())
    }

    #[test]
    fn test_invalid_code() {
        assert_eq!(Err(InvalidFieldTypeCode('0')), FieldType::parse("0"));
    }

    fn test_field_type(
        field_type: &FieldType,
        descriptor: &str,
        code: char,
        class_name: &str,
    ) -> Result<()> {
        assert_eq!(code, field_type.code());
        assert_eq!(class_name, field_type.class_name());
        let field_type_descriptor = field_type.descriptor();
        assert_eq!(descriptor.to_string(), field_type_descriptor);
        let parsed_field_type = FieldType::parse(&field_type_descriptor)?;
        assert_eq!(*field_type, parsed_field_type);
        Ok(())
    }

    #[test]
    fn test_base_boolean() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Boolean);

        assert_eq!("boolean", field_type.to_string());
        test_field_type(&field_type, "Z", 'Z', "boolean")
    }

    #[test]
    fn test_base_byte() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Byte);

        assert_eq!("byte", field_type.to_string());
        test_field_type(&field_type, "B", 'B', "byte")
    }

    #[test]
    fn test_base_char() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Char);

        assert_eq!("char", field_type.to_string());
        test_field_type(&field_type, "C", 'C', "char")
    }

    #[test]
    fn test_base_double() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Double);

        assert_eq!("double", field_type.to_string());
        test_field_type(&field_type, "D", 'D', "double")
    }

    #[test]
    fn test_base_float() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Float);

        assert_eq!("float", field_type.to_string());
        test_field_type(&field_type, "F", 'F', "float")
    }

    #[test]
    fn test_base_int() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Int);

        assert_eq!("int", field_type.to_string());
        test_field_type(&field_type, "I", 'I', "int")
    }

    #[test]
    fn test_base_long() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Long);

        assert_eq!("long", field_type.to_string());
        test_field_type(&field_type, "J", 'J', "long")
    }

    #[test]
    fn test_base_short() -> Result<()> {
        let field_type = FieldType::Base(BaseType::Short);

        assert_eq!("short", field_type.to_string());
        test_field_type(&field_type, "S", 'S', "short")
    }

    #[test]
    fn test_object() -> Result<()> {
        let field_type = FieldType::Object(JavaString::from("Foo"));

        assert_eq!("Foo", field_type.to_string());
        test_field_type(&field_type, "LFoo;", 'L', "Foo")
    }

    #[test]
    fn test_object_no_semicolon_invalid() {
        let descriptor = "Lfoo".to_string();
        assert_eq!(
            Err(InvalidFieldTypeDescriptor(descriptor.clone())),
            FieldType::parse(&descriptor)
        );
    }

    #[test]
    fn test_object_no_class_name_invalid() {
        let descriptor = "L;".to_string();
        assert_eq!(
            Err(InvalidFieldTypeDescriptor(descriptor.clone())),
            FieldType::parse(&descriptor)
        );
    }

    #[test]
    fn test_object_invalid_mutf8_class_name_is_lossy() -> Result<()> {
        assert_eq!(
            FieldType::Object(JavaString::from("\u{FFFD}")),
            FieldType::parse_bytes(b"L\xFF;", "Linvalid;")?
        );
        assert_eq!(
            (
                FieldType::Object(JavaString::from("\u{FFFD}")),
                b"L\xFF;".len()
            ),
            FieldType::parse_field_type_bytes(b"L\xFF;", "Linvalid;")?
        );
        Ok(())
    }

    #[test]
    fn test_array() -> Result<()> {
        let component_type = FieldType::Base(BaseType::Int);
        let field_type = FieldType::Array(component_type.into());

        assert_eq!("int[]", field_type.to_string());
        test_field_type(&field_type, "[I", '[', "[I")
    }

    #[test]
    fn test_parse_invalid() {
        let descriptor = "L".to_string();
        assert_eq!(
            Err(InvalidFieldTypeDescriptor("L".to_string())),
            FieldType::parse(&descriptor)
        );
    }

    #[test]
    fn test_class_name_base() {
        let field_type = FieldType::Base(BaseType::Int);
        assert_eq!("int", field_type.class_name());
        let field_type_array = FieldType::Array(Box::new(field_type));
        assert_eq!("[I", field_type_array.class_name());
        let field_type_multi_array = FieldType::Array(Box::new(field_type_array));
        assert_eq!("[[I", field_type_multi_array.class_name());
    }

    #[test]
    fn test_class_name_object() {
        let field_type = FieldType::Object(JavaString::from("java/lang/Object"));
        assert_eq!("java/lang/Object", field_type.class_name());
        let field_type_array = FieldType::Array(Box::new(field_type));
        assert_eq!("[Ljava/lang/Object;", field_type_array.class_name());
        let field_type_multi_array = FieldType::Array(Box::new(field_type_array));
        assert_eq!("[[Ljava/lang/Object;", field_type_multi_array.class_name());
    }

    #[test]
    fn test_parse_method_descriptor() -> Result<()> {
        let (parameters, return_type) =
            FieldType::parse_method_descriptor(JavaStr::try_from_str("()V")?)?;
        assert_eq!(parameters, [] as [FieldType; 0]);
        assert_eq!(return_type, None);

        let (parameters, return_type) =
            FieldType::parse_method_descriptor(JavaStr::try_from_str("()I")?)?;
        assert_eq!(parameters, [] as [FieldType; 0]);
        assert_eq!(return_type, Some(FieldType::Base(BaseType::Int)));

        let (parameters, return_type) =
            FieldType::parse_method_descriptor(JavaStr::try_from_str("(I)V")?)?;
        assert_eq!(parameters, vec![FieldType::Base(BaseType::Int)]);
        assert_eq!(return_type, None);

        let (parameters, return_type) =
            FieldType::parse_method_descriptor(JavaStr::try_from_str("(Ljava/lang/String;)V")?)?;
        assert_eq!(
            parameters,
            vec![FieldType::Object(JavaString::from("java/lang/String"))]
        );
        assert_eq!(return_type, None);

        let (parameters, return_type) =
            FieldType::parse_method_descriptor(JavaStr::try_from_str("(Ljava/lang/String;I)V")?)?;
        assert_eq!(
            parameters,
            vec![
                FieldType::Object(JavaString::from("java/lang/String")),
                FieldType::Base(BaseType::Int)
            ]
        );
        assert_eq!(return_type, None);

        let (parameters, return_type) =
            FieldType::parse_method_descriptor(JavaStr::try_from_str("(Ljava/lang/String;I)I")?)?;
        assert_eq!(
            parameters,
            vec![
                FieldType::Object(JavaString::from("java/lang/String")),
                FieldType::Base(BaseType::Int)
            ]
        );
        assert_eq!(return_type, Some(FieldType::Base(BaseType::Int)));

        Ok(())
    }

    #[test]
    fn descriptor_errors_match_the_public_parser() {
        for descriptor in ["", "[", "[["] {
            assert_eq!(
                FieldType::parse(descriptor),
                Err(InvalidFieldTypeDescriptor(descriptor.to_string()))
            );
        }
        for descriptor in ["(X)V", "(L;)V", "([)V", "()X", "()L;"] {
            let descriptor = JavaString::from(descriptor);
            assert_eq!(
                FieldType::parse_method_descriptor(&descriptor),
                Err(InvalidMethodDescriptor(descriptor.to_string()))
            );
            assert!(matches!(
                FieldType::method_descriptor_info(&descriptor),
                Err(InvalidMethodDescriptor(_))
            ));
        }
    }

    #[test]
    fn test_parse_method_descriptor_invalid() {
        let descriptor = String::new();
        assert!(matches!(
            FieldType::parse_method_descriptor(JavaStr::try_from_str(&descriptor).unwrap()),
            Err(InvalidMethodDescriptor(_))
        ));

        assert!(matches!(
            FieldType::parse_method_descriptor(JavaStr::try_from_str("()").unwrap()),
            Err(InvalidMethodDescriptor(_))
        ));
    }

    #[test]
    fn test_parse_field_type_bytes() -> Result<()> {
        let (ft, consumed) = FieldType::parse_field_type_bytes(b"I", "")?;
        assert_eq!(ft, FieldType::Base(BaseType::Int));
        assert_eq!(consumed, 1);

        let (ft, consumed) = FieldType::parse_field_type_bytes(b"J", "")?;
        assert_eq!(ft, FieldType::Base(BaseType::Long));
        assert_eq!(consumed, 1);

        let (ft, consumed) = FieldType::parse_field_type_bytes(b"S", "")?;
        assert_eq!(ft, FieldType::Base(BaseType::Short));
        assert_eq!(consumed, 1);

        let (ft, consumed) = FieldType::parse_field_type_bytes(b"Z", "")?;
        assert_eq!(ft, FieldType::Base(BaseType::Boolean));
        assert_eq!(consumed, 1);

        let (ft, consumed) = FieldType::parse_field_type_bytes(b"Ljava/lang/String;", "")?;
        assert_eq!(ft, FieldType::Object(JavaString::from("java/lang/String")));
        assert_eq!(consumed, 18);

        let (ft, consumed) = FieldType::parse_field_type_bytes(b"[Ljava/lang/String;", "")?;
        assert_eq!(
            ft,
            FieldType::Array(Box::new(FieldType::Object(JavaString::from(
                "java/lang/String"
            ))))
        );
        assert_eq!(consumed, 19);

        Ok(())
    }

    #[test]
    fn test_parse_field_type_bytes_invalid() {
        assert!(matches!(
            FieldType::parse_field_type_bytes(b"", ""),
            Err(InvalidFieldTypeDescriptor(_))
        ));
        assert!(matches!(
            FieldType::parse_field_type_bytes(b"Lmissing-semicolon", "Lmissing-semicolon"),
            Err(InvalidFieldTypeDescriptor(_))
        ));
    }

    #[test]
    fn test_object_internal_name_components() -> Result<()> {
        for name in [
            "Object",
            "java/lang/String",
            "pkg/Outer$Inner",
            "pkg/\u{1f600}",
        ] {
            let descriptor = format!("L{name};");
            let java_descriptor = JavaString::from(descriptor.as_str());
            let expected = FieldType::Object(JavaString::from(name));
            assert_eq!(FieldType::parse(&descriptor)?, expected);
            assert_eq!(FieldType::parse_java_str(&java_descriptor)?, expected);
        }
        for name in [
            "",
            "/Object",
            "pkg/",
            "pkg//Object",
            "java.lang.String",
            "pkg/[Object",
        ] {
            for descriptor in [format!("L{name};"), format!("[[L{name};")] {
                assert!(matches!(
                    FieldType::parse(&descriptor),
                    Err(InvalidFieldTypeDescriptor(_))
                ));
            }
        }
        Ok(())
    }
}
