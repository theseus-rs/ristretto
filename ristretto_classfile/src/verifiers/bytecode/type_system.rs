//! # JVM Verification Type System
//!
//! This module implements a rigorous JVM type system for bytecode verification
//! according to [JVMS §4.10.1.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1.2) (Type Checking Verification).
//!
//! The type system supports all verification types:
//! - Top: The universal supertype (used for second slot of category 2 types)
//! - Integer: Represents int, boolean, byte, char, and short values in locals and on the operand stack
//! - Boolean, Byte, Char, Short: Preserve narrow primitive types only as array components
//! - Float: Single precision floating point
//! - Long: 64-bit integer (category 2)
//! - Double: Double precision floating point (category 2)
//! - Null: The null reference type
//! - `UninitializedThis`: Reference to 'this' before superclass constructor is called
//! - Uninitialized(offset): Reference to a newly created but uninitialized object
//! - `Object(class_name)`: Reference to an instance of a class
//! - `Array(component_type)`: Reference to an array with specific component type
//!
//! # References
//!
//! - [JVMS §4.10.1.2 - Verification Type System](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1.2)

use std::borrow::Borrow;
use std::fmt::Display;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use crate::field_type::{ParsedBase, ParsedField};
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{BaseType, FieldType, JavaStr, JavaString};

fn static_java_str(
    cell: &'static OnceLock<&'static JavaStr>,
    literal: &'static str,
) -> &'static JavaStr {
    cell.get_or_init(|| {
        #[expect(
            clippy::expect_used,
            reason = "compile-time ASCII JVM internal class name is always valid MUTF-8"
        )]
        JavaStr::try_from_str(literal).expect("valid ASCII MUTF-8 class name")
    })
}

/// Cheaply-cloneable JVM internal class name stored in [`VerificationType::Object`].
///
/// Well-known JVM types (`java/lang/Object`, `java/lang/String`, `java/lang/Throwable`, etc.)
/// use zero-cost `'static` slices; other class names share an `Arc<JavaString>` so `aload`,
/// `dup`, `Frame::clone`, and `Frame::merge` perform zero heap allocations.
#[derive(Clone, Debug)]
pub enum ClassName {
    /// Static reference to a well-known JVM class name (zero allocation, zero refcount).
    Static(&'static JavaStr),
    /// Reference-counted owned class name (cheap `Arc::clone`, pointer-fast equality).
    Shared(Arc<JavaString>),
}

impl ClassName {
    /// Well-known `"java/lang/Object"`.
    #[inline]
    #[must_use]
    pub fn object() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/Object"))
    }

    /// Well-known `"java/lang/String"`.
    #[inline]
    #[must_use]
    pub fn string() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/String"))
    }

    /// Well-known `"java/lang/Class"`.
    #[inline]
    #[must_use]
    pub fn class() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/Class"))
    }

    /// Well-known `"java/lang/Throwable"`.
    #[inline]
    #[must_use]
    pub fn throwable() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/Throwable"))
    }

    /// Well-known `"java/lang/Cloneable"`.
    #[inline]
    #[must_use]
    pub fn cloneable() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/Cloneable"))
    }

    /// Well-known `"java/io/Serializable"`.
    #[inline]
    #[must_use]
    pub fn serializable() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/io/Serializable"))
    }

    /// Well-known `"java/lang/invoke/MethodHandle"`.
    #[inline]
    #[must_use]
    pub fn method_handle() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/invoke/MethodHandle"))
    }

    /// Well-known `"java/lang/invoke/MethodType"`.
    #[inline]
    #[must_use]
    pub fn method_type() -> Self {
        static CELL: OnceLock<&'static JavaStr> = OnceLock::new();
        Self::Static(static_java_str(&CELL, "java/lang/invoke/MethodType"))
    }

    /// Check if `bytes` matches a well-known static class name without allocating.
    #[inline]
    fn match_static(bytes: &[u8]) -> Option<Self> {
        if bytes.first().copied() != Some(b'j') {
            return None;
        }
        match bytes {
            b"java/lang/Object" => Some(Self::object()),
            b"java/lang/String" => Some(Self::string()),
            b"java/lang/Class" => Some(Self::class()),
            b"java/lang/Throwable" => Some(Self::throwable()),
            b"java/lang/Cloneable" => Some(Self::cloneable()),
            b"java/io/Serializable" => Some(Self::serializable()),
            b"java/lang/invoke/MethodHandle" => Some(Self::method_handle()),
            b"java/lang/invoke/MethodType" => Some(Self::method_type()),
            _ => None,
        }
    }

    /// Construct from a borrowed [`JavaStr`], returning a zero-alloc static variant for
    /// well-known JVM classes or reusing an entry from `cache`.
    #[inline]
    pub(crate) fn intern_or_static<'a>(
        cache: &mut ahash::AHashMap<&'a JavaStr, Self>,
        name: &'a JavaStr,
    ) -> Self {
        if let Some(static_name) = Self::match_static(name.as_bytes()) {
            return static_name;
        }
        if let Some(existing) = cache.get(name) {
            return existing.clone();
        }
        let shared = Self::Shared(Arc::new(name.to_owned()));
        cache.insert(name, shared.clone());
        shared
    }

    /// Construct from a borrowed [`JavaStr`], returning a zero-alloc static variant for
    /// well-known JVM classes.
    #[inline]
    #[must_use]
    pub fn from_java_str(name: &JavaStr) -> Self {
        Self::match_static(name.as_bytes())
            .unwrap_or_else(|| Self::Shared(Arc::new(name.to_owned())))
    }

    /// Construct from an owned [`JavaString`], reusing static singletons for well-known classes.
    #[inline]
    #[must_use]
    pub fn from_java_string(name: JavaString) -> Self {
        Self::match_static(name.as_bytes()).unwrap_or_else(|| Self::Shared(Arc::new(name)))
    }

    /// Borrow as a [`JavaStr`].
    #[inline]
    #[must_use]
    pub fn as_java_str(&self) -> &JavaStr {
        match self {
            Self::Static(s) => s,
            Self::Shared(s) => s.as_java_str(),
        }
    }
}

impl Deref for ClassName {
    type Target = JavaStr;

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_java_str()
    }
}

impl AsRef<JavaStr> for ClassName {
    #[inline]
    fn as_ref(&self) -> &JavaStr {
        self.as_java_str()
    }
}

impl Borrow<JavaStr> for ClassName {
    #[inline]
    fn borrow(&self) -> &JavaStr {
        self.as_java_str()
    }
}

impl PartialEq for ClassName {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) if std::ptr::eq(*a, *b) => true,
            (Self::Shared(a), Self::Shared(b)) if Arc::ptr_eq(a, b) => true,
            _ => self.as_java_str() == other.as_java_str(),
        }
    }
}

impl Eq for ClassName {}

impl Hash for ClassName {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_java_str().hash(state);
    }
}

impl Display for ClassName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self.as_java_str(), f)
    }
}

impl PartialEq<str> for ClassName {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_java_str() == other
    }
}

impl PartialEq<&str> for ClassName {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_java_str() == *other
    }
}

impl PartialEq<JavaStr> for ClassName {
    #[inline]
    fn eq(&self, other: &JavaStr) -> bool {
        self.as_java_str() == other
    }
}

impl PartialEq<&JavaStr> for ClassName {
    #[inline]
    fn eq(&self, other: &&JavaStr) -> bool {
        self.as_java_str() == *other
    }
}

impl PartialEq<JavaString> for ClassName {
    #[inline]
    fn eq(&self, other: &JavaString) -> bool {
        self.as_java_str() == other.as_java_str()
    }
}

impl From<JavaString> for ClassName {
    #[inline]
    fn from(value: JavaString) -> Self {
        Self::from_java_string(value)
    }
}

impl From<&JavaStr> for ClassName {
    #[inline]
    fn from(value: &JavaStr) -> Self {
        Self::from_java_str(value)
    }
}

impl From<&str> for ClassName {
    #[inline]
    fn from(value: &str) -> Self {
        Self::match_static(value.as_bytes())
            .unwrap_or_else(|| Self::Shared(Arc::new(JavaString::from(value))))
    }
}

/// Represents the verification types used in the JVM bytecode verification process.
///
/// These types correspond to the types defined in [JVMS §4.10.1.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1.2) for stack map frames.
/// The narrow primitive variants additionally preserve array component types; they are
/// not separate verification types for values in locals or on the operand stack.
/// The type system is designed for strict type checking during bytecode verification.
///
/// # Type Categories
///
/// Types are divided into two categories:
/// - **Category 1**: Takes one slot in locals/stack (`Integer`, `Float`, `Object`, etc.)
/// - **Category 2**: Takes two slots (`Long`, `Double`)
///
/// For category 2 types, the second slot is represented by `Top`.
///
/// # References
///
/// - [JVMS §4.10.1.2 - Verification Type System](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1.2)
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum VerificationType {
    /// Top type, used for:
    /// - The second slot of `Long` and `Double` values
    /// - Represents an unusable type in the type lattice
    ///
    /// # JVMS Reference
    /// Top is the universal supertype; it can absorb any type during merging.
    #[default]
    Top,

    /// Integer type; represents these JVM types in locals and on the operand stack:
    /// - `int`
    /// - `boolean`
    /// - `byte`
    /// - `char`
    /// - `short`
    ///
    /// # JVMS Reference
    /// Values of these types are treated as `int` in locals and on the operand stack.
    /// Array components retain their distinct primitive types.
    Integer,

    /// Boolean type, used only as an array component; scalar values use `Integer`.
    Boolean,
    /// Byte type, used only as an array component; scalar values use `Integer`.
    Byte,
    /// Char type, used only as an array component; scalar values use `Integer`.
    Char,
    /// Short type, used only as an array component; scalar values use `Integer`.
    Short,

    /// Float type; single precision floating point.
    Float,

    /// Long type - 64-bit integer (category 2).
    ///
    /// Takes two slots in locals/stack; the second slot must be `Top`.
    Long,

    /// Double type; double precision floating point (category 2).
    ///
    /// Takes two slots in locals/stack; the second slot must be `Top`.
    Double,

    /// Null type; the type of the null reference.
    ///
    /// Assignable to any reference type (Object or Array).
    Null,

    /// Uninitialized "this" type; used in constructors.
    ///
    /// Represents `this` before the superclass constructor has been invoked.
    /// After constructor invocation, becomes `Object(class_name)`.
    UninitializedThis,

    /// Uninitialized type; represents a newly created but uninitialized object.
    ///
    /// The `u16` is the bytecode offset of the `new` instruction that created this object.
    /// This allows tracking which uninitialized reference becomes which initialized type.
    Uninitialized(u16),

    /// Return bytecode offset used by legacy jsr/ret subroutines.
    ReturnAddress(u16),

    /// Object reference type.
    ///
    /// Contains the internal class name (e.g., "java/lang/String").
    /// For arrays represented as Object, the name is the array descriptor.
    Object(ClassName),

    /// Array reference type with explicit component type (reference-counted for cheap cloning).
    ///
    /// This provides proper array type checking including:
    /// - Covariance: `String[]` is a subtype of `Object[]`
    /// - Common interfaces: All arrays implement `Cloneable` and `Serializable`
    /// - Primitive arrays: `int[]`, `byte[]`, etc.
    Array(Arc<Self>),
}

impl VerificationType {
    /// Creates an object verification type from any name convertible to [`ClassName`].
    #[inline]
    #[must_use]
    pub fn object(name: impl Into<ClassName>) -> Self {
        Self::Object(name.into())
    }

    /// Creates a 1-D primitive array verification type using a pre-allocated singleton `Arc`.
    #[inline]
    #[must_use]
    pub fn primitive_array(component: Self) -> Self {
        static BOOL_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static BYTE_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static CHAR_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static SHORT_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static INT_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static FLOAT_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static LONG_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        static DOUBLE_ARR: OnceLock<Arc<VerificationType>> = OnceLock::new();
        match component {
            Self::Boolean => {
                Self::Array(Arc::clone(BOOL_ARR.get_or_init(|| Arc::new(Self::Boolean))))
            }
            Self::Byte => Self::Array(Arc::clone(BYTE_ARR.get_or_init(|| Arc::new(Self::Byte)))),
            Self::Char => Self::Array(Arc::clone(CHAR_ARR.get_or_init(|| Arc::new(Self::Char)))),
            Self::Short => Self::Array(Arc::clone(SHORT_ARR.get_or_init(|| Arc::new(Self::Short)))),
            Self::Integer => {
                Self::Array(Arc::clone(INT_ARR.get_or_init(|| Arc::new(Self::Integer))))
            }
            Self::Float => Self::Array(Arc::clone(FLOAT_ARR.get_or_init(|| Arc::new(Self::Float)))),
            Self::Long => Self::Array(Arc::clone(LONG_ARR.get_or_init(|| Arc::new(Self::Long)))),
            Self::Double => Self::Array(Arc::clone(
                DOUBLE_ARR.get_or_init(|| Arc::new(Self::Double)),
            )),
            other => Self::Array(Arc::new(other)),
        }
    }

    /// Creates the `java/lang/Object` type.
    #[inline]
    #[must_use]
    pub fn java_lang_object() -> Self {
        Self::Object(ClassName::object())
    }

    /// Creates the `java/lang/String` type.
    #[inline]
    #[must_use]
    pub fn java_lang_string() -> Self {
        Self::Object(ClassName::string())
    }

    /// Creates the `java/lang/Class` type.
    #[inline]
    #[must_use]
    pub fn java_lang_class() -> Self {
        Self::Object(ClassName::class())
    }

    /// Creates the `java/lang/Throwable` type.
    #[inline]
    #[must_use]
    pub fn java_lang_throwable() -> Self {
        Self::Object(ClassName::throwable())
    }

    /// Creates the `java/lang/Cloneable` type.
    #[inline]
    #[must_use]
    pub fn java_lang_cloneable() -> Self {
        Self::Object(ClassName::cloneable())
    }

    /// Creates the `java/io/Serializable` type.
    #[inline]
    #[must_use]
    pub fn java_io_serializable() -> Self {
        Self::Object(ClassName::serializable())
    }

    /// Returns `true` if this is a category 1 type (takes one slot).
    #[inline]
    #[must_use]
    pub const fn is_category1(&self) -> bool {
        !matches!(self, Self::Long | Self::Double)
    }

    /// Returns `true` if this is a category 2 type (takes two slots).
    #[inline]
    #[must_use]
    pub const fn is_category2(&self) -> bool {
        matches!(self, Self::Long | Self::Double)
    }

    /// Returns `true` if this is a reference type (Object, Array, Null, or Uninitialized).
    #[inline]
    #[must_use]
    pub const fn is_reference(&self) -> bool {
        matches!(
            self,
            Self::Object(_)
                | Self::Array(_)
                | Self::Null
                | Self::Uninitialized(_)
                | Self::UninitializedThis
        )
    }

    /// Returns `true` if this is an initialized reference type.
    #[inline]
    #[must_use]
    pub const fn is_initialized_reference(&self) -> bool {
        matches!(self, Self::Object(_) | Self::Array(_) | Self::Null)
    }

    /// Returns `true` if this is an uninitialized type.
    #[inline]
    #[must_use]
    pub const fn is_uninitialized(&self) -> bool {
        matches!(self, Self::Uninitialized(_) | Self::UninitializedThis)
    }

    /// Returns `true` if this is an array type.
    #[inline]
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    /// Returns `true` if this is `Integer`, the type for int, boolean, byte, char,
    /// and short values in locals and on the operand stack.
    ///
    /// Returns `false` for the narrow primitive array component variants.
    #[inline]
    #[must_use]
    pub const fn is_integer(&self) -> bool {
        matches!(self, Self::Integer)
    }

    /// Returns `true` if this is the Top type.
    #[inline]
    #[must_use]
    pub const fn is_top(&self) -> bool {
        matches!(self, Self::Top)
    }

    /// Returns `true` if this is the Null type.
    #[inline]
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Gets the component type if this is an array.
    ///
    /// Returns `None` if not an array type.
    #[must_use]
    pub fn component_type(&self) -> Option<&Self> {
        match self {
            Self::Array(component) => Some(component.as_ref()),
            _ => None,
        }
    }

    /// Gets the array dimension depth.
    ///
    /// Returns 0 for non-array types.
    #[must_use]
    pub fn array_dimensions(&self) -> usize {
        match self {
            Self::Array(component) => 1 + component.array_dimensions(),
            _ => 0,
        }
    }

    /// Gets the innermost element type of an array.
    ///
    /// For `int[][][]`, returns `Integer`.
    /// For non-arrays, returns `self`.
    #[must_use]
    pub fn element_type(&self) -> &Self {
        match self {
            Self::Array(component) => component.element_type(),
            _ => self,
        }
    }

    /// Creates an array type with this type as the component.
    #[must_use]
    pub fn make_array(self) -> Self {
        Self::primitive_array(self)
    }

    /// Converts a borrowed [`ParsedField`] directly to a [`VerificationType`] using `intern`
    /// for object class names (avoiding intermediate [`FieldType`] allocations).
    pub(crate) fn from_parsed_field_with<'a>(
        field: ParsedField<'a>,
        intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
    ) -> Result<Self> {
        let mut vtype = match field.base {
            ParsedBase::Primitive(base) => {
                if field.dimensions > 0 {
                    match base {
                        BaseType::Boolean => Self::Boolean,
                        BaseType::Byte => Self::Byte,
                        BaseType::Char => Self::Char,
                        BaseType::Short => Self::Short,
                        BaseType::Int => Self::Integer,
                        BaseType::Float => Self::Float,
                        BaseType::Long => Self::Long,
                        BaseType::Double => Self::Double,
                    }
                } else {
                    match base {
                        BaseType::Boolean
                        | BaseType::Byte
                        | BaseType::Short
                        | BaseType::Char
                        | BaseType::Int => Self::Integer,
                        BaseType::Float => Self::Float,
                        BaseType::Long => Self::Long,
                        BaseType::Double => Self::Double,
                    }
                }
            }
            ParsedBase::Object(bytes) => {
                let class_str = JavaStr::from_mutf8(bytes)
                    .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                Self::Object(intern(class_str))
            }
        };
        if field.dimensions > 0 {
            vtype = Self::primitive_array(vtype);
            for _ in 1..field.dimensions {
                vtype = Self::Array(Arc::new(vtype));
            }
        }
        Ok(vtype)
    }

    /// Converts a borrowed [`ParsedField`] directly to a [`VerificationType`].
    pub(crate) fn from_parsed_field(field: ParsedField<'_>) -> Result<Self> {
        Self::from_parsed_field_with(field, &mut ClassName::from_java_str)
    }

    /// Converts a `FieldType` to a `VerificationType`.
    ///
    /// This is used when parsing method descriptors to determine parameter and return types.
    /// Scalar boolean, byte, char, and short types become `Integer`, while array
    /// components retain their distinct primitive types, including in nested arrays.
    ///
    /// # Arguments
    ///
    /// * `field_type` - The field type from a descriptor
    ///
    /// # Returns
    ///
    /// The corresponding verification type.
    #[must_use]
    pub fn from_field_type(field_type: &FieldType) -> Self {
        match field_type {
            FieldType::Base(base) => match base {
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Short
                | BaseType::Char
                | BaseType::Int => Self::Integer,
                BaseType::Float => Self::Float,
                BaseType::Long => Self::Long,
                BaseType::Double => Self::Double,
            },
            FieldType::Object(class_name) => Self::Object(ClassName::from_java_str(class_name)),
            FieldType::Array(component) => Self::primitive_array(match component.as_ref() {
                FieldType::Base(BaseType::Boolean) => Self::Boolean,
                FieldType::Base(BaseType::Byte) => Self::Byte,
                FieldType::Base(BaseType::Char) => Self::Char,
                FieldType::Base(BaseType::Short) => Self::Short,
                other => Self::from_field_type(other),
            }),
        }
    }

    /// Converts a `newarray` type code to its primitive array component type.
    ///
    /// Boolean, byte, char, and short components retain their distinct types.
    ///
    /// # Arguments
    ///
    /// * `atype` - The array type code (4-11)
    ///
    /// # Returns
    ///
    /// The corresponding verification type for the array component.
    ///
    /// # Errors
    ///
    /// Returns an error if the type code is invalid.
    pub fn from_array_type_code(atype: u8) -> Result<Self> {
        match atype {
            4 => Ok(Self::Boolean),
            5 => Ok(Self::Char),
            8 => Ok(Self::Byte),
            9 => Ok(Self::Short),
            10 => Ok(Self::Integer),
            6 => Ok(Self::Float),  // T_FLOAT
            7 => Ok(Self::Double), // T_DOUBLE
            11 => Ok(Self::Long),  // T_LONG
            _ => Err(VerifyError::InvalidArrayTypeCode(atype)),
        }
    }

    /// Converts to a field type descriptor string.
    ///
    /// Array component types are preserved. Scalar boolean, byte, char, and short
    /// types normalized to `Integer` by `from_field_type` produce `I`.
    /// Returns `None` for verification types without a field descriptor.
    #[must_use]
    pub fn to_descriptor(&self) -> Option<JavaString> {
        match self {
            Self::Integer => Some(JavaString::from("I")),
            Self::Boolean => Some(JavaString::from("Z")),
            Self::Byte => Some(JavaString::from("B")),
            Self::Char => Some(JavaString::from("C")),
            Self::Short => Some(JavaString::from("S")),
            Self::Float => Some(JavaString::from("F")),
            Self::Long => Some(JavaString::from("J")),
            Self::Double => Some(JavaString::from("D")),
            Self::Object(name) => {
                JavaString::from_mutf8([b"L", name.as_bytes(), b";"].concat()).ok()
            }
            Self::Array(component) => {
                let desc = component.to_descriptor()?;
                JavaString::from_mutf8([b"[", desc.as_bytes()].concat()).ok()
            }
            _ => None,
        }
    }

    /// Zero-allocation assignability check against a target class internal name (non-array).
    ///
    /// Equivalent to `self.is_assignable_to(&VerificationType::object(target_class), context)`
    /// without allocating a temporary [`VerificationType::Object`].
    ///
    /// # Arguments
    ///
    /// * `target_class` - The internal name of the target class (e.g., `java/lang/Object`)
    /// * `context` - The verification context for class hierarchy checks
    ///
    /// # Errors
    ///
    /// Returns an error if the class hierarchy cannot be resolved.
    pub fn is_assignable_to_class<C: VerificationContext>(
        &self,
        target_class: &JavaStr,
        context: &C,
    ) -> Result<bool> {
        match self {
            Self::Null => Ok(true),
            Self::Object(source) => {
                if source.as_java_str() == target_class {
                    return Ok(true);
                }
                context.is_assignable(target_class, source.as_java_str())
            }
            Self::Array(_) => Ok(target_class == "java/lang/Object"
                || target_class == "java/lang/Cloneable"
                || target_class == "java/io/Serializable"),
            _ => Ok(false),
        }
    }

    /// Zero-allocation assignability check against a borrowed [`ParsedField`] descriptor.
    ///
    /// Equivalent to `self.is_assignable_to(&VerificationType::from_parsed_field(target)?, context)`
    /// without allocating any `JavaString` or `Arc` for object/array parameter or field descriptors.
    pub(crate) fn is_assignable_to_parsed_field<C: VerificationContext>(
        &self,
        target: ParsedField<'_>,
        context: &C,
    ) -> Result<bool> {
        if target.dimensions == 0 {
            return match target.base {
                ParsedBase::Primitive(base) => Ok(match base {
                    BaseType::Boolean
                    | BaseType::Byte
                    | BaseType::Short
                    | BaseType::Char
                    | BaseType::Int => *self == Self::Integer,
                    BaseType::Float => *self == Self::Float,
                    BaseType::Long => *self == Self::Long,
                    BaseType::Double => *self == Self::Double,
                }),
                ParsedBase::Object(bytes) => {
                    let target_class = JavaStr::from_mutf8(bytes)
                        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                    self.is_assignable_to_class(target_class, context)
                }
            };
        }
        // Target is an array of `target.dimensions >= 1` dimensions.
        match self {
            Self::Null => Ok(true),
            Self::Array(source_comp) => {
                let mut cur = source_comp.as_ref();
                for _ in 1..target.dimensions {
                    match cur {
                        Self::Array(inner) => cur = inner.as_ref(),
                        Self::Null => return Ok(true),
                        _ => return Ok(false),
                    }
                }
                match target.base {
                    ParsedBase::Primitive(base) => {
                        let expected = match base {
                            BaseType::Boolean => Self::Boolean,
                            BaseType::Byte => Self::Byte,
                            BaseType::Char => Self::Char,
                            BaseType::Short => Self::Short,
                            BaseType::Int => Self::Integer,
                            BaseType::Float => Self::Float,
                            BaseType::Long => Self::Long,
                            BaseType::Double => Self::Double,
                        };
                        Ok(*cur == expected)
                    }
                    ParsedBase::Object(bytes) => {
                        if cur.is_primitive() {
                            return Ok(false);
                        }
                        let target_class = JavaStr::from_mutf8(bytes)
                            .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                        cur.is_assignable_to_class(target_class, context)
                    }
                }
            }
            _ => Ok(false),
        }
    }

    /// Checks if this type is assignable to the target type.
    ///
    /// Implements the type assignability rules from [JVMS §4.10.1.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1.2).
    ///
    /// # Type Hierarchy
    ///
    /// The type assignability rules are:
    /// - `Top` is assignable from everything
    /// - `Null` is assignable to any reference type
    /// - Subtype relationships for objects
    /// - Array covariance for reference arrays
    /// - Array types implement `Cloneable` and `Serializable`
    ///
    /// # Arguments
    ///
    /// * `target` - The target type to check assignability to
    /// * `context` - The verification context for class hierarchy checks
    ///
    /// # Errors
    ///
    /// Returns an error if the class hierarchy cannot be resolved.
    #[expect(clippy::match_same_arms)]
    pub fn is_assignable_to<C: VerificationContext>(
        &self,
        target: &Self,
        context: &C,
    ) -> Result<bool> {
        // Same type is always assignable
        if self == target {
            return Ok(true);
        }

        match (self, target) {
            // Top absorbs everything
            (_, Self::Top) => Ok(true),

            // Nothing is assignable to a more specific type from Top
            (Self::Top, _) => Ok(false),

            // Null is assignable to any reference type
            (Self::Null, target) => Ok(target.is_initialized_reference()),

            // Object-to-Object assignability
            (Self::Object(source), Self::Object(target)) => {
                context.is_assignable(target.as_java_str(), source.as_java_str())
            }

            // Array-to-Object assignability
            (Self::Array(_), Self::Object(target)) => {
                // Arrays are assignable to Object, Cloneable, and Serializable
                Ok(*target == "java/lang/Object"
                    || *target == "java/lang/Cloneable"
                    || *target == "java/io/Serializable")
            }

            // Array-to-Array assignability (covariance for reference arrays)
            (Self::Array(source_comp), Self::Array(target_comp)) => {
                // Primitive arrays are only assignable to the same type
                if source_comp.is_primitive()
                    || source_comp.is_category2()
                    || matches!(source_comp.as_ref(), Self::Float)
                {
                    Ok(source_comp == target_comp)
                } else {
                    // Reference arrays are covariant
                    source_comp.is_assignable_to(target_comp, context)
                }
            }

            // Uninitialized types are only assignable to themselves (checked above)
            (Self::Uninitialized(_) | Self::UninitializedThis, _) => Ok(false),

            // Everything else is not assignable
            _ => Ok(false),
        }
    }

    /// Computes the Least Upper Bound (LUB) of two types.
    ///
    /// The LUB is the most specific type that is a supertype of both types.
    /// This is used for merging types at control flow merge points.
    ///
    /// # JVMS Reference
    ///
    /// - [JVMS §4.10.1.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.10.1.2) for the type merging rules.
    ///
    /// # Arguments
    ///
    /// * `other` - The other type to merge with
    /// * `context` - The verification context for class hierarchy checks
    ///
    /// # Returns
    ///
    /// The merged type, or `Top` if types are incompatible.
    ///
    /// # Errors
    ///
    /// Returns an error if the class hierarchy cannot be resolved.
    pub fn merge<C: VerificationContext>(&self, other: &Self, context: &C) -> Result<Self> {
        // Same types merge to themselves
        if self == other {
            return Ok(self.clone());
        }

        match (self, other) {
            // Top absorbs everything
            (Self::Top, _) | (_, Self::Top) => Ok(Self::Top),

            // Null merges with reference types to produce the reference type
            (Self::Null, other) | (other, Self::Null) => {
                if other.is_initialized_reference() {
                    Ok(other.clone())
                } else {
                    Ok(Self::Top)
                }
            }

            // Object-to-Object merge: find common superclass
            (Self::Object(c1), Self::Object(c2)) => {
                let common = context.common_superclass(c1.as_java_str(), c2.as_java_str())?;
                Ok(Self::Object(ClassName::from_java_string(common)))
            }

            // Array-to-Object merge
            (Self::Array(_), Self::Object(obj)) | (Self::Object(obj), Self::Array(_)) => {
                // The common type of an array and an object is Object
                // (unless the object is Cloneable or Serializable)
                if *obj == "java/lang/Cloneable" || *obj == "java/io/Serializable" {
                    Ok(Self::Object(obj.clone()))
                } else {
                    Ok(Self::java_lang_object())
                }
            }

            // Array-to-Array merge
            (Self::Array(comp1), Self::Array(comp2)) => {
                // For primitive arrays, if they differ, merge to Object
                if comp1.is_primitive()
                    || comp1.is_category2()
                    || matches!(comp1.as_ref(), Self::Float)
                    || comp2.is_primitive()
                    || comp2.is_category2()
                    || matches!(comp2.as_ref(), Self::Float)
                {
                    Ok(Self::java_lang_object())
                } else {
                    // Reference arrays: merge component types
                    let merged_comp = comp1.merge(comp2, context)?;
                    Ok(Self::Array(Arc::new(merged_comp)))
                }
            }

            // Uninitialized types of different origins merge to Top
            (Self::Uninitialized(_), Self::Uninitialized(_))
            | (Self::UninitializedThis, Self::UninitializedThis) => {
                // Same uninitialized types were handled at the top
                Ok(Self::Top)
            }

            // Incompatible primitive types merge to Top
            _ => Ok(Self::Top),
        }
    }
}

impl VerificationType {
    fn is_primitive(&self) -> bool {
        matches!(
            self,
            Self::Integer
                | Self::Boolean
                | Self::Byte
                | Self::Char
                | Self::Short
                | Self::Float
                | Self::Long
                | Self::Double
        )
    }
}

impl Display for VerificationType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Top => write!(f, "top"),
            Self::ReturnAddress(offset) => write!(f, "returnAddress({offset})"),
            Self::Integer => write!(f, "int"),
            Self::Boolean => write!(f, "boolean"),
            Self::Byte => write!(f, "byte"),
            Self::Char => write!(f, "char"),
            Self::Short => write!(f, "short"),
            Self::Float => write!(f, "float"),
            Self::Long => write!(f, "long"),
            Self::Double => write!(f, "double"),
            Self::Null => write!(f, "null"),
            Self::UninitializedThis => write!(f, "uninitializedThis"),
            Self::Uninitialized(offset) => write!(f, "uninitialized({offset})"),
            Self::Object(name) => write!(f, "{name}"),
            Self::Array(component) => write!(f, "{component}[]"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verifiers::bytecode::handlers::test_utils;
    use crate::verifiers::context::MemberAccess;
    use crate::{JavaStr, JavaString};

    struct MockContext;

    impl VerificationContext for MockContext {
        fn verify_member_access(&self, _access: &MemberAccess<'_>) -> Result<()> {
            // This fixture models accessible members; access-policy failures have dedicated cases.
            Ok(())
        }

        fn is_subclass(&self, subclass: &JavaStr, superclass: &JavaStr) -> Result<bool> {
            // Simple mock: String is a subclass of Object
            if (subclass == "java/lang/String" && superclass == "java/lang/Object")
                || subclass == superclass
            {
                Ok(true)
            } else {
                Ok(false)
            }
        }

        fn is_assignable(&self, target: &JavaStr, source: &JavaStr) -> Result<bool> {
            self.is_subclass(source, target)
        }

        fn common_superclass(&self, class1: &JavaStr, class2: &JavaStr) -> Result<JavaString> {
            if class1 == "error" || class2 == "error" {
                return Err(VerifyError::VerifyError(
                    "common superclass failure".to_string(),
                ));
            }
            if class1 == class2 {
                Ok(class1.to_owned())
            } else {
                Ok("java/lang/Object".into())
            }
        }
    }

    #[test]
    fn test_is_category1() {
        assert!(VerificationType::Integer.is_category1());
        assert!(VerificationType::Float.is_category1());
        assert!(VerificationType::Null.is_category1());
        assert!(VerificationType::java_lang_object().is_category1());
        assert!(!VerificationType::Long.is_category1());
        assert!(!VerificationType::Double.is_category1());
    }

    #[test]
    fn test_is_category2() {
        assert!(VerificationType::Long.is_category2());
        assert!(VerificationType::Double.is_category2());
        assert!(!VerificationType::Integer.is_category2());
    }

    #[test]
    fn test_is_reference() {
        assert!(VerificationType::Null.is_reference());
        assert!(VerificationType::java_lang_object().is_reference());
        assert!(VerificationType::Array(Arc::new(VerificationType::Integer)).is_reference());
        assert!(VerificationType::UninitializedThis.is_reference());
        assert!(VerificationType::Uninitialized(0).is_reference());
        assert!(!VerificationType::Integer.is_reference());
        assert!(!VerificationType::Top.is_reference());
    }

    #[test]
    fn test_array_operations() {
        let int_array = VerificationType::Integer.make_array();
        assert!(int_array.is_array());
        assert_eq!(int_array.array_dimensions(), 1);
        assert_eq!(int_array.component_type(), Some(&VerificationType::Integer));
        assert_eq!(int_array.element_type(), &VerificationType::Integer);

        let int_2d_array = int_array.make_array();
        assert_eq!(int_2d_array.array_dimensions(), 2);
        assert_eq!(int_2d_array.element_type(), &VerificationType::Integer);
    }

    #[test]
    fn test_from_field_type() {
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Base(BaseType::Int)),
            VerificationType::Integer
        );
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Base(BaseType::Long)),
            VerificationType::Long
        );
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Object(JavaString::from(
                "java/lang/String"
            ))),
            VerificationType::object("java/lang/String")
        );
    }

    #[test]
    fn test_assignability_same_type() {
        let ctx = MockContext;
        assert!(
            VerificationType::Integer
                .is_assignable_to(&VerificationType::Integer, &ctx)
                .unwrap()
        );
    }

    #[test]
    fn test_assignability_to_top() {
        let ctx = MockContext;
        assert!(
            VerificationType::Integer
                .is_assignable_to(&VerificationType::Top, &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::java_lang_object()
                .is_assignable_to(&VerificationType::Top, &ctx)
                .unwrap()
        );
    }

    #[test]
    fn test_null_assignability() {
        let ctx = MockContext;
        assert!(
            VerificationType::Null
                .is_assignable_to(&VerificationType::java_lang_object(), &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::Null
                .is_assignable_to(
                    &VerificationType::Array(Arc::new(VerificationType::Integer)),
                    &ctx
                )
                .unwrap()
        );
        assert!(
            !VerificationType::Null
                .is_assignable_to(&VerificationType::Integer, &ctx)
                .unwrap()
        );
    }

    #[test]
    fn test_array_to_object_assignability() {
        let ctx = MockContext;
        let int_array = VerificationType::Array(Arc::new(VerificationType::Integer));

        assert!(
            int_array
                .is_assignable_to(&VerificationType::java_lang_object(), &ctx)
                .unwrap()
        );
        assert!(
            int_array
                .is_assignable_to(&VerificationType::java_lang_cloneable(), &ctx)
                .unwrap()
        );
        assert!(
            int_array
                .is_assignable_to(&VerificationType::java_io_serializable(), &ctx)
                .unwrap()
        );
    }

    #[test]
    fn test_merge_same_types() {
        let ctx = MockContext;
        assert_eq!(
            VerificationType::Integer
                .merge(&VerificationType::Integer, &ctx)
                .unwrap(),
            VerificationType::Integer
        );
    }

    #[test]
    fn test_merge_with_top() {
        let ctx = MockContext;
        assert_eq!(
            VerificationType::Integer
                .merge(&VerificationType::Top, &ctx)
                .unwrap(),
            VerificationType::Top
        );
    }

    #[test]
    fn test_merge_null_with_reference() {
        let ctx = MockContext;
        assert_eq!(
            VerificationType::Null
                .merge(&VerificationType::java_lang_object(), &ctx)
                .unwrap(),
            VerificationType::java_lang_object()
        );
    }

    #[test]
    fn test_merge_incompatible_primitives() {
        let ctx = MockContext;
        assert_eq!(
            VerificationType::Integer
                .merge(&VerificationType::Float, &ctx)
                .unwrap(),
            VerificationType::Top
        );
    }

    #[test]
    fn test_display() {
        assert_eq!(VerificationType::Top.to_string(), "top");
        assert_eq!(VerificationType::Integer.to_string(), "int");
        assert_eq!(VerificationType::Long.to_string(), "long");
        assert_eq!(VerificationType::Null.to_string(), "null");
        assert_eq!(
            VerificationType::UninitializedThis.to_string(),
            "uninitializedThis"
        );
        assert_eq!(
            VerificationType::Uninitialized(7).to_string(),
            "uninitialized(7)"
        );
        assert_eq!(
            VerificationType::object("java/lang/String").to_string(),
            "java/lang/String"
        );
        assert_eq!(
            VerificationType::Array(Arc::new(VerificationType::Integer)).to_string(),
            "int[]"
        );
    }

    #[test]
    fn test_constructors_predicates_and_descriptors() {
        assert_eq!(
            VerificationType::java_lang_string(),
            VerificationType::object("java/lang/String")
        );
        assert_eq!(
            VerificationType::java_lang_class(),
            VerificationType::object("java/lang/Class")
        );
        assert_eq!(
            VerificationType::java_lang_throwable(),
            VerificationType::object("java/lang/Throwable")
        );

        assert!(VerificationType::Null.is_initialized_reference());
        assert!(!VerificationType::UninitializedThis.is_initialized_reference());
        assert!(VerificationType::UninitializedThis.is_uninitialized());
        assert!(VerificationType::Uninitialized(9).is_uninitialized());
        assert!(!VerificationType::Integer.is_uninitialized());
        assert!(!VerificationType::Integer.is_array());
        assert!(VerificationType::Integer.is_integer());
        assert!(VerificationType::Top.is_top());
        assert!(!VerificationType::Integer.is_top());
        assert!(VerificationType::Null.is_null());
        assert_eq!(None, VerificationType::Integer.component_type());
        assert_eq!(0, VerificationType::Integer.array_dimensions());
        assert_eq!(
            &VerificationType::Integer,
            VerificationType::Integer.element_type()
        );

        assert_eq!(
            Some(JavaString::from("I")),
            VerificationType::Integer.to_descriptor()
        );
        assert_eq!(
            Some(JavaString::from("F")),
            VerificationType::Float.to_descriptor()
        );
        assert_eq!(
            Some(JavaString::from("J")),
            VerificationType::Long.to_descriptor()
        );
        assert_eq!(
            Some(JavaString::from("D")),
            VerificationType::Double.to_descriptor()
        );
        assert_eq!(
            Some(JavaString::from("Ljava/lang/String;")),
            VerificationType::java_lang_string().to_descriptor()
        );
        assert_eq!(
            Some(JavaString::from("[I")),
            VerificationType::Integer.make_array().to_descriptor()
        );
        assert_eq!(None, VerificationType::Top.to_descriptor());
    }

    #[test]
    fn test_from_field_type_and_array_type_codes() {
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Base(BaseType::Boolean)),
            VerificationType::Integer
        );
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Base(BaseType::Float)),
            VerificationType::Float
        );
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Base(BaseType::Double)),
            VerificationType::Double
        );
        assert_eq!(
            VerificationType::from_field_type(&FieldType::Array(Box::new(FieldType::Base(
                BaseType::Int
            )))),
            VerificationType::Array(Arc::new(VerificationType::Integer))
        );

        for (code, expected) in [
            (4, VerificationType::Boolean),
            (5, VerificationType::Char),
            (8, VerificationType::Byte),
            (9, VerificationType::Short),
            (10, VerificationType::Integer),
        ] {
            assert_eq!(
                expected,
                VerificationType::from_array_type_code(code).unwrap()
            );
        }
        assert_eq!(
            VerificationType::Float,
            VerificationType::from_array_type_code(6).unwrap()
        );
        assert_eq!(
            VerificationType::Double,
            VerificationType::from_array_type_code(7).unwrap()
        );
        assert_eq!(
            VerificationType::Long,
            VerificationType::from_array_type_code(11).unwrap()
        );
        assert_eq!(
            Err(VerifyError::InvalidArrayTypeCode(12)),
            VerificationType::from_array_type_code(12)
        );
    }

    #[test]
    fn test_assignability_remaining_cases() {
        let ctx = MockContext;
        assert!(
            !VerificationType::Top
                .is_assignable_to(&VerificationType::Integer, &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::java_lang_string()
                .is_assignable_to(&VerificationType::java_lang_object(), &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::java_lang_object()
                .is_assignable_to(&VerificationType::java_lang_string(), &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .is_assignable_to(&VerificationType::Float, &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .make_array()
                .is_assignable_to(&VerificationType::java_lang_string(), &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::Integer
                .make_array()
                .is_assignable_to(&VerificationType::Integer.make_array(), &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .make_array()
                .is_assignable_to(&VerificationType::Float.make_array(), &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::java_lang_string()
                .make_array()
                .is_assignable_to(&VerificationType::java_lang_object().make_array(), &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Uninitialized(1)
                .is_assignable_to(&VerificationType::java_lang_object(), &ctx)
                .unwrap()
        );
    }

    #[test]
    fn test_merge_object_null_and_primitive_cases() {
        let ctx = MockContext;
        assert_eq!(
            "java/lang/String",
            ctx.common_superclass(
                &JavaStr::cow_from_str("java/lang/String"),
                &JavaStr::cow_from_str("java/lang/String")
            )
            .unwrap()
        );
        assert_eq!(
            VerificationType::Top,
            VerificationType::Null
                .merge(&VerificationType::UninitializedThis, &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::java_lang_object(),
            VerificationType::java_lang_object()
                .merge(&VerificationType::Null, &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::java_lang_object(),
            VerificationType::java_lang_string()
                .merge(&VerificationType::java_lang_object(), &ctx)
                .unwrap()
        );
        let error_object = VerificationType::object("error");
        let other_object = VerificationType::object("other");
        assert!(error_object.merge(&other_object, &ctx).is_err());
        let handler_ctx = test_utils::MockContext::PERMISSIVE;
        let handler_error_object = VerificationType::object("error");
        let handler_other_object = VerificationType::object("other");
        assert!(
            handler_error_object
                .merge(&handler_other_object, &handler_ctx)
                .is_err()
        );
        assert_eq!(
            VerificationType::Top,
            VerificationType::Integer
                .merge(&VerificationType::Float, &handler_ctx)
                .unwrap()
        );
    }

    #[test]
    fn test_merge_array_cases() {
        let ctx = MockContext;
        let handler_ctx = test_utils::MockContext::PERMISSIVE;
        let error_object = VerificationType::object("error");
        let other_object = VerificationType::object("other");
        let handler_error_object = VerificationType::object("error");
        let handler_other_object = VerificationType::object("other");

        assert_eq!(
            VerificationType::java_lang_cloneable(),
            VerificationType::Integer
                .make_array()
                .merge(&VerificationType::java_lang_cloneable(), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::java_io_serializable(),
            VerificationType::java_io_serializable()
                .merge(&VerificationType::Integer.make_array(), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::java_lang_object(),
            VerificationType::Integer
                .make_array()
                .merge(&VerificationType::java_lang_string(), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::Integer.make_array(),
            VerificationType::Integer
                .make_array()
                .merge(&VerificationType::Integer.make_array(), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::java_lang_object(),
            VerificationType::Integer
                .make_array()
                .merge(&VerificationType::Float.make_array(), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::java_lang_object().make_array(),
            VerificationType::java_lang_string()
                .make_array()
                .merge(&VerificationType::java_lang_object().make_array(), &ctx)
                .unwrap()
        );
        assert!(
            error_object
                .make_array()
                .merge(&other_object.make_array(), &ctx)
                .is_err()
        );
        assert!(
            handler_error_object
                .make_array()
                .merge(&handler_other_object.make_array(), &handler_ctx)
                .is_err()
        );
        assert_eq!(
            VerificationType::java_lang_object().make_array(),
            VerificationType::java_lang_string()
                .make_array()
                .merge(
                    &VerificationType::java_lang_object().make_array(),
                    &handler_ctx
                )
                .unwrap()
        );
    }

    #[test]
    fn test_merge_uninitialized_cases() {
        let ctx = MockContext;
        let handler_ctx = test_utils::MockContext::PERMISSIVE;

        assert_eq!(
            VerificationType::Top,
            VerificationType::Uninitialized(1)
                .merge(&VerificationType::Uninitialized(2), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::Top,
            VerificationType::UninitializedThis
                .merge(&VerificationType::Uninitialized(2), &ctx)
                .unwrap()
        );
        assert_eq!(
            VerificationType::Top,
            VerificationType::Uninitialized(1)
                .merge(&VerificationType::Uninitialized(2), &handler_ctx)
                .unwrap()
        );
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn test_class_name_traits_display_and_parsed_field_assignability() {
        use std::borrow::Borrow;

        let cn = ClassName::from_java_str(&JavaStr::cow_from_str("java/lang/String"));
        let as_ref_val: &JavaStr = cn.as_ref();
        let borrow_val: &JavaStr = cn.borrow();
        assert_eq!(as_ref_val, "java/lang/String");
        assert_eq!(borrow_val, "java/lang/String");
        assert_eq!(format!("{cn}"), "java/lang/String");
        assert_eq!(cn, *"java/lang/String");
        assert_eq!(cn, "java/lang/String");
        assert_eq!(cn, *as_ref_val);
        assert_eq!(cn, as_ref_val);
        let owned = JavaString::from("java/lang/String");
        assert_eq!(cn, owned);

        // VerificationType Display for remaining variants
        assert_eq!(
            format!("{}", VerificationType::ReturnAddress(4)),
            "returnAddress(4)"
        );
        assert_eq!(format!("{}", VerificationType::Boolean), "boolean");
        assert_eq!(format!("{}", VerificationType::Byte), "byte");
        assert_eq!(format!("{}", VerificationType::Char), "char");
        assert_eq!(format!("{}", VerificationType::Short), "short");

        // is_assignable_to_class for Array and non-reference
        let ctx = MockContext;
        let arr = VerificationType::Integer.make_array();
        assert!(
            arr.is_assignable_to_class(&JavaStr::cow_from_str("java/lang/Object"), &ctx)
                .unwrap()
        );
        assert!(
            arr.is_assignable_to_class(&JavaStr::cow_from_str("java/lang/Cloneable"), &ctx)
                .unwrap()
        );
        assert!(
            arr.is_assignable_to_class(&JavaStr::cow_from_str("java/io/Serializable"), &ctx)
                .unwrap()
        );
        assert!(
            !arr.is_assignable_to_class(&JavaStr::cow_from_str("java/lang/String"), &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .is_assignable_to_class(&JavaStr::cow_from_str("java/lang/Object"), &ctx)
                .unwrap()
        );

        // is_assignable_to_parsed_field edge cases (Null, 2D arrays, primitive arrays, object arrays, non-array, invalid MUTF-8)
        let null_ty = VerificationType::Null;
        let obj_arr_s = JavaStr::cow_from_str("[Ljava/lang/Object;");
        let obj_2d_s = JavaStr::cow_from_str("[[Ljava/lang/Object;");
        let obj_arr_field = FieldType::parse_field_descriptor_borrowed(&obj_arr_s).unwrap();
        let obj_2d_field = FieldType::parse_field_descriptor_borrowed(&obj_2d_s).unwrap();
        assert!(
            null_ty
                .is_assignable_to_parsed_field(obj_arr_field, &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .is_assignable_to_parsed_field(obj_arr_field, &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .make_array()
                .is_assignable_to_parsed_field(obj_arr_field, &ctx)
                .unwrap()
        );
        assert!(
            !VerificationType::Integer
                .make_array()
                .is_assignable_to_parsed_field(obj_2d_field, &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::Null
                .make_array()
                .is_assignable_to_parsed_field(obj_2d_field, &ctx)
                .unwrap()
        );
        assert!(
            VerificationType::java_lang_string()
                .make_array()
                .make_array()
                .is_assignable_to_parsed_field(obj_2d_field, &ctx)
                .unwrap()
        );

        for (desc, vty) in [
            ("[Z", VerificationType::Boolean),
            ("[B", VerificationType::Byte),
            ("[C", VerificationType::Char),
            ("[S", VerificationType::Short),
            ("[I", VerificationType::Integer),
            ("[F", VerificationType::Float),
            ("[J", VerificationType::Long),
            ("[D", VerificationType::Double),
        ] {
            let desc_s = JavaStr::cow_from_str(desc);
            let pf = FieldType::parse_field_descriptor_borrowed(&desc_s).unwrap();
            assert!(
                vty.make_array()
                    .is_assignable_to_parsed_field(pf, &ctx)
                    .unwrap()
            );
        }

        // Invalid MUTF-8 in ParsedBase::Object
        let bad_scalar = ParsedField {
            dimensions: 0,
            base: ParsedBase::Object(&[0xFF]),
        };
        assert!(VerificationType::from_parsed_field(bad_scalar).is_err());
        assert!(
            VerificationType::java_lang_object()
                .is_assignable_to_parsed_field(bad_scalar, &ctx)
                .is_err()
        );
        let bad_arr = ParsedField {
            dimensions: 1,
            base: ParsedBase::Object(&[0xFF]),
        };
        assert!(
            VerificationType::java_lang_object()
                .make_array()
                .is_assignable_to_parsed_field(bad_arr, &ctx)
                .is_err()
        );
    }
}
