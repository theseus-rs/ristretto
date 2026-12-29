use crate::Error::InvalidValueType;
use crate::gc_object::{
    FlatGuard, FlatObjectView, FlatRefArrayWriteGuard, FlatReference, FlatReferenceMut,
    FlatSliceMut, FlatSliceRef, GcObject, values_equal_with_visited,
};
use crate::reference::Reference;
use crate::{Class, Object, Result};
use ahash::AHashSet;
use ristretto_classfile::BaseType;
use ristretto_gc::{
    GarbageCollector, TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY,
    TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY,
    TYPE_ID_SHORT_ARRAY,
};
use std::fmt::{self, Display};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Read projection over inline flat Immix primitive array memory (zero locking).
pub type ReferenceReadProjection<'a, T> = FlatSliceRef<'a, T>;

/// Mutable projection over inline flat Immix primitive array memory (zero locking).
pub type ReferenceWriteProjection<'a, T> = FlatSliceMut<'a, T>;

/// Represents a JVM value in the Ristretto VM.
///
/// Managed object references are stored directly as flat Immix [`GcObject`] handles
/// (16-byte `ObjectHeader` + inline packed fields/arrays, zero `RwLock`, zero `HeapBuffer`).
#[derive(Clone, Debug)]
pub enum Value {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Object(Option<GcObject>),
    Unused,
}

impl Value {
    /// Returns a JVM `null` object reference value (`Value::Object(None)`).
    ///
    /// Prefer `.unwrap_or_else(Value::null)` over `.unwrap_or(Value::Object(None))` so callers do
    /// not eagerly construct and drop a [`Value`] on the `Some` path.
    #[inline]
    #[must_use]
    pub const fn null() -> Self {
        Self::Object(None)
    }

    /// Creates a new flat Immix-backed Java object value (panics only on OOM).
    ///
    /// Prefer [`Value::try_new_object`] or [`Value::try_new_object_async`] in non-test runtime
    /// paths so managed heap exhaustion propagates cleanly as `OutOfMemoryError`.
    ///
    /// # Panics
    /// Panics if managed heap memory cannot satisfy the allocation.
    #[expect(clippy::expect_used, reason = "infallible convenience constructor")]
    pub fn new_object(collector: &Arc<GarbageCollector>, reference: Reference) -> Self {
        Self::try_new_object(collector, reference).expect("managed heap allocation failed")
    }

    /// Fallibly allocates/publishes a Java object or array directly into flat Immix storage.
    ///
    /// # Errors
    /// Returns a GC allocation error if the managed budget or allocator is exhausted.
    pub fn try_new_object(collector: &Arc<GarbageCollector>, reference: Reference) -> Result<Self> {
        let flat = reference.into_flat(collector)?;
        Ok(Self::Object(Some(flat)))
    }

    /// Asynchronously allocates/publishes a Java object or array into flat Immix storage,
    /// awaiting collection recovery instead of running synchronous recovery inline.
    ///
    /// # Errors
    /// Returns a managed allocation or collection error after bounded async recovery.
    pub async fn try_new_object_async(
        collector: &Arc<GarbageCollector>,
        reference: Reference,
    ) -> Result<Self> {
        let flat = reference.into_flat_async(collector).await?;
        Ok(Self::Object(Some(flat)))
    }

    /// Fallibly allocates an optional Java reference.
    ///
    /// # Errors
    /// Returns a managed allocation error.
    pub fn try_new_opt_object(
        collector: &Arc<GarbageCollector>,
        reference: Option<Reference>,
    ) -> Result<Self> {
        match reference {
            Some(reference) => Self::try_new_object(collector, reference),
            None => Ok(Self::Object(None)),
        }
    }

    /// Fallibly publishes a Java instance into flat Immix storage (zero-copy if already flat).
    ///
    /// # Errors
    /// Returns a managed allocation error.
    pub fn try_from_object(collector: &Arc<GarbageCollector>, object: Object) -> Result<Self> {
        Ok(Self::Object(Some(object.into_flat(collector)?)))
    }

    /// Asynchronously publishes a Java instance into flat Immix storage (zero-copy if already flat).
    ///
    /// # Errors
    /// Returns a managed allocation error.
    pub async fn try_from_object_async(
        collector: &Arc<GarbageCollector>,
        object: Object,
    ) -> Result<Self> {
        Ok(Self::Object(Some(object.into_flat_async(collector).await?)))
    }

    /// Directly allocates a flat zero-initialized Java instance asynchronously.
    ///
    /// # Errors
    /// Returns a managed allocation or layout error.
    pub async fn try_new_instance_async(
        collector: &Arc<GarbageCollector>,
        class: &Arc<Class>,
    ) -> Result<Self> {
        Ok(Self::Object(Some(
            GcObject::try_new_instance_async(collector, class).await?,
        )))
    }

    /// Directly allocates a flat zero-initialized primitive array asynchronously.
    ///
    /// # Errors
    /// Returns a managed allocation error.
    pub async fn try_new_primitive_array_async(
        collector: &Arc<GarbageCollector>,
        base_type: &BaseType,
        len: usize,
    ) -> Result<Self> {
        Ok(Self::Object(Some(
            GcObject::try_new_primitive_array_async(collector, base_type, len).await?,
        )))
    }

    /// Directly allocates a flat all-null reference array asynchronously.
    ///
    /// # Errors
    /// Returns a managed allocation error.
    pub async fn try_new_reference_array_async(
        collector: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        len: usize,
    ) -> Result<Self> {
        Ok(Self::Object(Some(
            GcObject::try_new_reference_array_async(collector, class, len).await?,
        )))
    }

    /// Creates a new nullable object value (panics on OOM).
    ///
    /// Prefer [`Value::try_new_opt_object`] in non-test runtime paths.
    pub fn new_opt_object(collector: &Arc<GarbageCollector>, reference: Option<Reference>) -> Self {
        match reference {
            Some(reference) => Self::new_object(collector, reference),
            None => Self::Object(None),
        }
    }

    /// Creates a new object value from an `Object` (panics on OOM).
    ///
    /// Prefer [`Value::try_from_object`] or [`Value::try_from_object_async`] in non-test runtime
    /// paths.
    pub fn from_object(collector: &Arc<GarbageCollector>, object: Object) -> Self {
        Self::new_object(collector, Reference::from(object))
    }

    /// Converts the value to a `bool`.
    ///
    /// # Errors
    /// Returns an error if not an `Int` or `java/lang/Boolean`.
    pub fn as_bool(&self) -> Result<bool> {
        if let Self::Int(value) = self {
            Ok(*value != 0)
        } else {
            self.as_reference()?.as_bool()
        }
    }

    /// Converts the value to a `char`.
    ///
    /// # Errors
    /// Returns an error if not an `Int` or `java/lang/Character`.
    pub fn as_char(&self) -> Result<char> {
        if let Self::Int(value) = self {
            char::from_u32(value.cast_unsigned())
                .ok_or_else(|| InvalidValueType("Invalid char value".to_owned()))
        } else {
            self.as_reference()?.as_char()
        }
    }

    /// Converts the value to an `i8`.
    ///
    /// # Errors
    /// Returns an error if not an `Int` or `java/lang/Byte`.
    pub fn as_i8(&self) -> Result<i8> {
        if let Self::Int(value) = self {
            Ok(i8::try_from(*value)?)
        } else {
            self.as_reference()?.as_i8()
        }
    }

    /// Converts the value to a `u8`.
    ///
    /// # Errors
    /// Returns an error if not convertible to `u8`.
    pub fn as_u8(&self) -> Result<u8> {
        Ok(u8::try_from(self.as_i8()?)?)
    }

    /// Converts the value to an `i16`.
    ///
    /// # Errors
    /// Returns an error if not an `Int` or `java/lang/Short`.
    pub fn as_i16(&self) -> Result<i16> {
        if let Self::Int(value) = self {
            Ok(i16::try_from(*value)?)
        } else {
            self.as_reference()?.as_i16()
        }
    }

    /// Converts the value to a `u16`.
    ///
    /// # Errors
    /// Returns an error if not convertible to `u16`.
    pub fn as_u16(&self) -> Result<u16> {
        Ok(u16::try_from(self.as_i16()?)?)
    }

    /// Converts the value to an `i32`.
    ///
    /// # Errors
    /// Returns an error if not an `Int` or `java/lang/Integer`.
    pub fn as_i32(&self) -> Result<i32> {
        if let Self::Int(value) = self {
            Ok(*value)
        } else {
            self.as_reference()?.as_i32()
        }
    }

    /// Converts the value to a `u32`.
    ///
    /// # Errors
    /// Returns an error if not convertible to `u32`.
    pub fn as_u32(&self) -> Result<u32> {
        Ok(u32::try_from(self.as_i32()?)?)
    }

    /// Converts the value to an `i64`.
    ///
    /// # Errors
    /// Returns an error if not a `Long` or `java/lang/Long`.
    pub fn as_i64(&self) -> Result<i64> {
        if let Self::Long(value) = self {
            Ok(*value)
        } else {
            self.as_reference()?.as_i64()
        }
    }

    /// Converts the value to a `u64`.
    ///
    /// # Errors
    /// Returns an error if not convertible to `u64`.
    pub fn as_u64(&self) -> Result<u64> {
        Ok(u64::try_from(self.as_i64()?)?)
    }

    /// Converts the value to an `isize`.
    ///
    /// # Errors
    /// Returns an error if not convertible to `isize`.
    pub fn as_isize(&self) -> Result<isize> {
        Ok(isize::try_from(self.as_i64()?)?)
    }

    /// Converts the value to a `usize`.
    ///
    /// # Errors
    /// Returns an error if not convertible to `usize`.
    pub fn as_usize(&self) -> Result<usize> {
        Ok(usize::try_from(self.as_u64()?)?)
    }

    /// Converts the value to an `f32`.
    ///
    /// # Errors
    /// Returns an error if not a `Float` or `java/lang/Float`.
    pub fn as_f32(&self) -> Result<f32> {
        if let Self::Float(value) = self {
            Ok(*value)
        } else {
            self.as_reference()?.as_f32()
        }
    }

    /// Converts the value to an `f64`.
    ///
    /// # Errors
    /// Returns an error if not a `Double` or `java/lang/Double`.
    pub fn as_f64(&self) -> Result<f64> {
        if let Self::Double(value) = self {
            Ok(*value)
        } else {
            self.as_reference()?.as_f64()
        }
    }

    /// Returns true if the value is Java `null`.
    #[inline]
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Object(None))
    }

    /// Returns true if the value is a non-null managed object/array reference.
    #[inline]
    #[must_use]
    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(Some(_)))
    }

    /// Returns true if the value is a JVM category-1 computational value.
    #[inline]
    #[must_use]
    pub fn is_category_1(&self) -> bool {
        !self.is_category_2()
    }

    /// Returns true if the value is a JVM category-2 computational value (`long`/`double`).
    #[inline]
    #[must_use]
    pub fn is_category_2(&self) -> bool {
        matches!(self, Self::Long(_) | Self::Double(_))
    }

    /// Returns a zero-lock classified read view over this managed reference.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a non-null object/array.
    #[inline]
    pub fn as_reference(&self) -> Result<FlatGuard<FlatReference<'_>>> {
        match self {
            Self::Object(Some(obj)) => Ok(FlatGuard(obj.as_reference()?)),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock classified mutable view over this managed reference.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a non-null object/array.
    #[inline]
    pub fn as_reference_mut(&self) -> Result<FlatGuard<FlatReferenceMut<'_>>> {
        match self {
            Self::Object(Some(obj)) => Ok(FlatGuard(obj.as_reference_mut()?)),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `boolean[]` (stored as `i8`).
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `boolean[]`.
    #[inline]
    pub fn as_bool_vec_ref(&self) -> Result<FlatSliceRef<'_, i8>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_BOOLEAN_ARRAY, "boolean array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `boolean[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `boolean[]`.
    #[inline]
    pub fn as_bool_vec_mut(&self) -> Result<FlatSliceMut<'_, i8>> {
        match self {
            Self::Object(Some(obj)) => {
                obj.as_prim_slice_mut(TYPE_ID_BOOLEAN_ARRAY, "boolean array")
            }
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `byte[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `byte[]`.
    #[inline]
    pub fn as_byte_vec_ref(&self) -> Result<FlatSliceRef<'_, i8>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_BYTE_ARRAY, "byte array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `byte[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `byte[]`.
    #[inline]
    pub fn as_byte_vec_mut(&self) -> Result<FlatSliceMut<'_, i8>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_BYTE_ARRAY, "byte array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `char[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `char[]`.
    #[inline]
    pub fn as_char_vec_ref(&self) -> Result<FlatSliceRef<'_, u16>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_CHAR_ARRAY, "char array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `char[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `char[]`.
    #[inline]
    pub fn as_char_vec_mut(&self) -> Result<FlatSliceMut<'_, u16>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_CHAR_ARRAY, "char array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `short[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `short[]`.
    #[inline]
    pub fn as_short_vec_ref(&self) -> Result<FlatSliceRef<'_, i16>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_SHORT_ARRAY, "short array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `short[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `short[]`.
    #[inline]
    pub fn as_short_vec_mut(&self) -> Result<FlatSliceMut<'_, i16>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_SHORT_ARRAY, "short array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over an `int[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an `int[]`.
    #[inline]
    pub fn as_int_vec_ref(&self) -> Result<FlatSliceRef<'_, i32>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_INT_ARRAY, "int array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over an `int[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an `int[]`.
    #[inline]
    pub fn as_int_vec_mut(&self) -> Result<FlatSliceMut<'_, i32>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_INT_ARRAY, "int array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `long[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `long[]`.
    #[inline]
    pub fn as_long_vec_ref(&self) -> Result<FlatSliceRef<'_, i64>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_LONG_ARRAY, "long array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `long[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `long[]`.
    #[inline]
    pub fn as_long_vec_mut(&self) -> Result<FlatSliceMut<'_, i64>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_LONG_ARRAY, "long array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `float[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `float[]`.
    #[inline]
    pub fn as_float_vec_ref(&self) -> Result<FlatSliceRef<'_, f32>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_FLOAT_ARRAY, "float array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `float[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `float[]`.
    #[inline]
    pub fn as_float_vec_mut(&self) -> Result<FlatSliceMut<'_, f32>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_FLOAT_ARRAY, "float array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock slice view over a `double[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `double[]`.
    #[inline]
    pub fn as_double_vec_ref(&self) -> Result<FlatSliceRef<'_, f64>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice(TYPE_ID_DOUBLE_ARRAY, "double array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable slice view over a `double[]`.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a `double[]`.
    #[inline]
    pub fn as_double_vec_mut(&self) -> Result<FlatSliceMut<'_, f64>> {
        match self {
            Self::Object(Some(obj)) => obj.as_prim_slice_mut(TYPE_ID_DOUBLE_ARRAY, "double array"),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns `(Arc<Class>, Vec<Value>)` for a reference array (`Object[]`).
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a reference array.
    pub fn as_class_vec_ref(&self) -> Result<(Arc<Class>, Vec<Self>)> {
        match self {
            Self::Object(Some(obj)) => obj.as_class_vec_ref(),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns `(Arc<Class>, FlatRefArrayWriteGuard)` for a reference array (`Object[]`).
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a reference array.
    pub fn as_class_vec_mut(&self) -> Result<(Arc<Class>, FlatRefArrayWriteGuard<'_>)> {
        match self {
            Self::Object(Some(obj)) => obj.as_class_vec_mut(),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock view over a flat Java class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a class instance.
    #[inline]
    pub fn as_object_ref(&self) -> Result<FlatGuard<FlatObjectView<'_>>> {
        match self {
            Self::Object(Some(obj)) => Ok(FlatGuard(obj.as_object_view()?)),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable view over a flat Java class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a class instance.
    #[inline]
    pub fn as_object_mut(&self) -> Result<FlatGuard<FlatObjectView<'_>>> {
        match self {
            Self::Object(Some(obj)) => Ok(FlatGuard(obj.as_object_view()?)),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock read-only raw byte view over any primitive array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a primitive array.
    #[inline]
    pub fn as_bytes(&self) -> Result<FlatSliceRef<'_, u8>> {
        match self {
            Self::Object(Some(obj)) => obj.as_bytes(),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Returns a zero-lock mutable raw byte view over any primitive array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a primitive array.
    #[inline]
    pub fn as_bytes_mut(&self) -> Result<FlatSliceMut<'_, u8>> {
        match self {
            Self::Object(Some(obj)) => obj.as_bytes_mut(),
            _ => Err(InvalidValueType("Expected a reference value".to_owned())),
        }
    }

    /// Extracts a Rust `String` from a `java/lang/String` instance.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/String`.
    pub fn as_string(&self) -> Result<String> {
        self.as_object_ref()?.as_string()
    }
}

impl Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(value) => write!(f, "int({value})"),
            Self::Long(value) => write!(f, "long({value})"),
            Self::Float(value) => write!(f, "float({value})"),
            Self::Double(value) => write!(f, "double({value})"),
            Self::Object(Some(value)) => Display::fmt(value, f),
            Self::Object(None) => write!(f, "Object(null)"),
            Self::Unused => write!(f, "unused"),
        }
    }
}

impl Eq for Value {}

impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Int(value) => value.hash(state),
            Self::Long(value) => value.hash(state),
            Self::Float(value) => value.to_bits().hash(state),
            Self::Double(value) => value.to_bits().hash(state),
            Self::Object(Some(reference)) => {
                if let Ok(r) = reference.as_reference() {
                    r.hash(state);
                }
            }
            Self::Object(None) => 0.hash(state),
            Self::Unused => (-1).hash(state),
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        let mut visited = AHashSet::new();
        values_equal_with_visited(self, other, &mut visited)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Int(i32::from(value))
    }
}

impl From<i8> for Value {
    fn from(value: i8) -> Self {
        Self::Int(i32::from(value))
    }
}

impl From<u8> for Value {
    fn from(value: u8) -> Self {
        Self::Int(i32::from(value))
    }
}

impl From<char> for Value {
    fn from(value: char) -> Self {
        Self::Int(value as i32)
    }
}

impl From<i16> for Value {
    fn from(value: i16) -> Self {
        Self::Int(i32::from(value))
    }
}

impl From<u16> for Value {
    fn from(value: u16) -> Self {
        Self::Int(i32::from(value))
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Self {
        Self::Int(value)
    }
}

impl From<u32> for Value {
    fn from(value: u32) -> Self {
        Self::Int(value.cast_signed())
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Long(value)
    }
}

impl From<u64> for Value {
    fn from(value: u64) -> Self {
        Self::Long(value.cast_signed())
    }
}

impl From<isize> for Value {
    fn from(value: isize) -> Self {
        Self::Long(value as i64)
    }
}

impl From<usize> for Value {
    fn from(value: usize) -> Self {
        #[expect(clippy::cast_possible_wrap)]
        Self::Long(value as i64)
    }
}

impl From<f32> for Value {
    fn from(value: f32) -> Self {
        Self::Float(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::Double(value)
    }
}

impl TryInto<Vec<Self>> for Value {
    type Error = crate::Error;

    fn try_into(self) -> Result<Vec<Self>> {
        let (_class, values) = self.as_class_vec_ref()?;
        Ok(values)
    }
}

impl From<GcObject> for Value {
    fn from(value: GcObject) -> Self {
        Self::Object(Some(value))
    }
}

impl From<Option<GcObject>> for Value {
    fn from(value: Option<GcObject>) -> Self {
        Self::Object(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Class, Object, Reference, runtime};
    use ristretto_classfile::JavaStr;

    fn test_ref(collector: &Arc<GarbageCollector>, reference: impl Into<Reference>) -> Value {
        Value::new_object(collector, reference.into())
    }

    async fn load_class(class: &str) -> Result<Arc<Class>> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        class_loader.load(JavaStr::try_from_str(class)?).await
    }

    #[test]
    fn test_primitive_formats_and_categories() {
        assert_eq!("int(42)", Value::Int(42).to_string());
        assert_eq!("long(42)", Value::Long(42).to_string());
        assert_eq!("float(42.1)", Value::Float(42.1).to_string());
        assert_eq!("double(42.1)", Value::Double(42.1).to_string());
        assert_eq!("Object(null)", Value::Object(None).to_string());
        assert!(Value::Int(1).is_category_1());
        assert!(Value::Long(1).is_category_2());
        assert!(Value::Double(1.0).is_category_2());
    }

    #[test]
    fn test_flat_primitive_arrays_and_bytes_views() -> Result<()> {
        let gc = GarbageCollector::new();
        let val = test_ref(&gc, vec![1i8, 2, 3]);
        assert_eq!(val.to_string(), "byte[1, 2, 3]");
        assert_eq!(&*val.as_byte_vec_ref()?, &[1i8, 2, 3]);
        {
            let mut slice = val.as_byte_vec_mut()?;
            slice[1] = 9;
        }
        assert_eq!(&*val.as_byte_vec_ref()?, &[1i8, 9, 3]);
        assert_eq!(&*val.as_bytes()?, &[1u8, 9, 3]);
        drop(val);
        gc.collect_full()?;
        assert_eq!(gc.managed_bytes(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn boxed_integral_views_preserve_the_java_value_and_its_unsigned_bits() -> Result<()> {
        let gc = GarbageCollector::new();
        for (class, field) in [
            ("java.lang.Byte", Value::Int(-1)),
            ("java.lang.Short", Value::Int(-1)),
            ("java.lang.Integer", Value::Int(-1)),
            ("java.lang.Long", Value::Long(-1)),
        ] {
            let mut staged = Object::new(load_class(class).await?)?;
            staged.set_value("value", field)?;
            let value = Value::try_new_object(&gc, Reference::Object(staged.clone()))?;
            let flat = value.as_reference()?;
            match class {
                "java.lang.Byte" => {
                    assert_eq!((staged.as_u8()?, flat.as_u8()?), (u8::MAX, u8::MAX));
                    assert_eq!(value.as_i8()?, -1);
                    assert!(flat.as_u16().is_err());
                }
                "java.lang.Short" => {
                    assert_eq!((staged.as_u16()?, flat.as_u16()?), (u16::MAX, u16::MAX));
                    assert_eq!(value.as_i16()?, -1);
                    assert!(flat.as_u32().is_err());
                }
                "java.lang.Integer" => {
                    assert_eq!((staged.as_u32()?, flat.as_u32()?), (u32::MAX, u32::MAX));
                    assert_eq!(value.as_i32()?, -1);
                    assert!(flat.as_u64().is_err());
                }
                _ => {
                    assert_eq!((staged.as_u64()?, flat.as_u64()?), (u64::MAX, u64::MAX));
                    assert_eq!(value.as_i64()?, -1);
                    assert_eq!((staged.as_isize()?, flat.as_isize()?), (-1, -1));
                    assert_eq!(
                        (staged.as_usize()?, flat.as_usize()?),
                        (usize::MAX, usize::MAX)
                    );
                    assert!(flat.as_u8().is_err());
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_flat_reference_array_and_equality() -> Result<()> {
        let gc = GarbageCollector::new();
        let arr_class = load_class("[Ljava/lang/Object;").await?;
        let elem = test_ref(&gc, vec![7i32, 8]);
        let arr = Value::try_new_object(
            &gc,
            Reference::try_from((arr_class, vec![elem.clone(), Value::Object(None)]))?,
        )?;
        let (cls, elems) = arr.as_class_vec_ref()?;
        assert_eq!(cls.name(), "[Ljava/lang/Object;");
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0], elem);
        assert!(elems[1].is_null());
        {
            let (_cls, mut guard) = arr.as_class_vec_mut()?;
            guard[1] = elem.clone();
        }
        let (_cls, elems) = arr.as_class_vec_ref()?;
        assert_eq!(elems[1], elem);
        Ok(())
    }

    #[tokio::test]
    async fn test_flat_object_clone_and_reclamation() -> Result<()> {
        let gc = GarbageCollector::new();
        let int_class = load_class("java.lang.Integer").await?;
        let mut obj = Object::new_in_async(&gc, int_class).await?;
        obj.set_value("value", Value::Int(1234))?;
        let val = Value::try_from_object_async(&gc, obj).await?;
        assert!(val.is_object());
        if let Value::Object(Some(flat)) = &val {
            let cloned = Value::Object(Some(flat.try_clone_async().await?));
            assert_eq!(cloned.as_i32()?, 1234);
            assert_eq!(val, cloned);
        }
        drop(val);
        gc.collect_full()?;
        assert_eq!(gc.managed_bytes(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_gc_object_safe_after_collector_drop() -> Result<()> {
        use std::collections::hash_map::DefaultHasher;

        let gc = GarbageCollector::new();
        let weak_gc = Arc::downgrade(&gc);
        let int_class = load_class("java.lang.Integer").await?;
        let mut obj = Object::new_in_async(&gc, int_class).await?;
        obj.set_value("value", Value::Int(7))?;
        let object_val = Value::try_from_object_async(&gc, obj).await?;
        let array_val = test_ref(&gc, vec![1i8, 2, 3]);
        drop(gc);

        // Escaped `GcObject` handles keep the owning collector alive so formatting, equality,
        // hashing, and all accessors remain valid until the last handle drops.
        assert_eq!(object_val.as_i32()?, 7);
        assert_eq!(format!("{object_val}"), "Integer(7)");
        assert!(format!("{object_val:?}").contains("java/lang/Integer"));
        assert_eq!(format!("{array_val}"), "byte[1, 2, 3]");
        assert_eq!(&*array_val.as_byte_vec_ref()?, &[1i8, 2, 3]);
        assert_eq!(&*array_val.as_bytes()?, &[1u8, 2, 3]);
        assert_eq!(object_val, object_val);
        assert_ne!(object_val, array_val);

        let mut hasher = DefaultHasher::new();
        object_val.hash(&mut hasher);
        array_val.hash(&mut hasher);

        assert!(object_val.is_object() && array_val.is_object());
        if let (Value::Object(Some(object_handle)), Value::Object(Some(array_handle))) =
            (&object_val, &array_val)
        {
            assert_eq!(object_handle.class_name()?, "java/lang/Integer");
            assert_eq!(array_handle.array_len(), Some(3));
            assert_eq!(
                array_handle.array_get_ordered(1, std::sync::atomic::Ordering::Acquire)?,
                Value::Int(2)
            );
        }

        drop(object_val);
        drop(array_val);
        assert!(
            weak_gc.upgrade().is_none(),
            "dropping escaped handles must release the collector"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_value_async_instance_opt_object_accessors_display_and_hash() -> Result<()> {
        use std::collections::hash_map::DefaultHasher;

        let gc = GarbageCollector::new();
        let obj_class = load_class("java.lang.Object").await?;
        let val_inst = Value::try_new_instance_async(&gc, &obj_class).await?;
        assert!(val_inst.is_object());

        let opt_none = Value::new_opt_object(&gc, None);
        assert!(opt_none.is_null());
        let opt_some = Value::new_opt_object(&gc, Some(Reference::from(vec![true, false])));
        assert_eq!(&*opt_some.as_bool_vec_ref()?, &[1i8, 0]);
        opt_some.as_bool_vec_mut()?[0] = 0;
        assert_eq!(&*opt_some.as_bool_vec_ref()?, &[0i8, 0]);
        let byte_arr = Value::new_object(&gc, Reference::from(vec![1i8, 2]));
        byte_arr.as_bytes_mut()?[0] = 9;
        assert_eq!(&*byte_arr.as_bytes()?, &[9u8, 2]);
        assert_eq!(&*byte_arr.as_byte_vec_ref()?, &[9i8, 2]);
        byte_arr.as_byte_vec_mut()?[1] = 8;

        // Exercise positive typed slice ref/mut accessors for every primitive array kind.
        let char_arr = Value::new_object(&gc, Reference::from(vec!['a', 'b']));
        char_arr.as_char_vec_mut()?[0] = u16::from(b'z');
        assert_eq!(char_arr.as_char_vec_ref()?[0], u16::from(b'z'));

        let short_arr = Value::new_object(&gc, Reference::from(vec![1i16, 2]));
        short_arr.as_short_vec_mut()?[0] = 7;
        assert_eq!(short_arr.as_short_vec_ref()?[0], 7);

        let int_arr = Value::new_object(&gc, Reference::from(vec![10i32, 20]));
        int_arr.as_int_vec_mut()?[0] = 30;
        assert_eq!(int_arr.as_int_vec_ref()?[0], 30);

        let long_arr = Value::new_object(&gc, Reference::from(vec![100i64, 200]));
        long_arr.as_long_vec_mut()?[0] = 300;
        assert_eq!(long_arr.as_long_vec_ref()?[0], 300);

        let float_arr = Value::new_object(&gc, Reference::from(vec![1.0f32, 2.0]));
        float_arr.as_float_vec_mut()?[0] = 3.0;
        assert!((float_arr.as_float_vec_ref()?[0] - 3.0).abs() < f32::EPSILON);

        let double_arr = Value::new_object(&gc, Reference::from(vec![4.0f64, 5.0]));
        double_arr.as_double_vec_mut()?[0] = 6.0;
        assert!((double_arr.as_double_vec_ref()?[0] - 6.0).abs() < f64::EPSILON);

        assert!(Value::Int(1).as_class_vec_ref().is_err());

        // From<GcObject> and From<Option<GcObject>>
        let raw_gc_obj = GcObject::try_new_instance(&gc, &obj_class)?;
        let v_from_obj = Value::from(raw_gc_obj.clone());
        assert!(v_from_obj.is_object());
        let v_from_opt = Value::from(Some(raw_gc_obj));
        assert!(v_from_opt.is_object());

        // Surrogate char error in Value::as_char.
        assert!(Value::Int(0xD800).as_char().is_err());

        // Display and Hash for Unused and Object(None).
        assert_eq!(format!("{}", Value::Unused), "unused");
        assert_eq!(format!("{}", Value::Object(None)), "Object(null)");
        let mut h = DefaultHasher::new();
        Value::Unused.hash(&mut h);
        Value::Object(None).hash(&mut h);

        // Non-object error paths across every typed slice accessor on Value.
        let non_obj = Value::Int(1);
        assert!(non_obj.as_bool_vec_ref().is_err());
        assert!(non_obj.as_bool_vec_mut().is_err());
        assert!(non_obj.as_byte_vec_ref().is_err());
        assert!(non_obj.as_byte_vec_mut().is_err());
        assert!(non_obj.as_char_vec_ref().is_err());
        assert!(non_obj.as_char_vec_mut().is_err());
        assert!(non_obj.as_short_vec_ref().is_err());
        assert!(non_obj.as_short_vec_mut().is_err());
        assert!(non_obj.as_int_vec_ref().is_err());
        assert!(non_obj.as_int_vec_mut().is_err());
        assert!(non_obj.as_long_vec_ref().is_err());
        assert!(non_obj.as_long_vec_mut().is_err());
        assert!(non_obj.as_float_vec_ref().is_err());
        assert!(non_obj.as_float_vec_mut().is_err());
        assert!(non_obj.as_double_vec_ref().is_err());
        assert!(non_obj.as_double_vec_mut().is_err());
        assert!(non_obj.as_class_vec_mut().is_err());
        assert!(non_obj.as_bytes().is_err());
        assert!(non_obj.as_bytes_mut().is_err());
        Ok(())
    }
}
