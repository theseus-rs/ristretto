use crate::Error::{FieldNotFound, InvalidValueType, ParseError};
use crate::field::FieldKey;
use crate::gc_object::{FlatReference, GcObject};
use crate::{Class, Field, Result, Value};
use ahash::AHashSet;
use ristretto_classfile::JAVA_8;
use ristretto_gc::GarbageCollector;
use std::fmt::{Debug, Display};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone)]
enum ObjectInner {
    /// Live flat Immix-allocated Java instance (`Object::new_in` / `Object::new_in_async`).
    Flat { class: Arc<Class>, object: GcObject },
    /// Standalone detached builder used only by legacy `Object::new(class)` without a collector;
    /// converted into a flat Immix `GcObject` when published into a [`Value`].
    Detached {
        class: Arc<Class>,
        values: Box<[Value]>,
    },
}

/// Represents a Java object instance (either directly flat-allocated in Immix or detached prior to publication).
#[derive(Clone)]
pub struct Object {
    inner: ObjectInner,
}

impl Object {
    /// Creates a detached Java instance with zero-initialized default fields (no GC required).
    ///
    /// # Errors
    /// Returns an error if the class layout or reference-slot metadata is invalid.
    pub fn new(class: Arc<Class>) -> Result<Self> {
        let layout = class.instance_layout()?;
        if layout.reference_kind.is_some() {
            let _ = class.conditional_referent_slot(&layout.fields)?;
        }
        let values: Box<[Value]> = layout
            .fields
            .iter()
            .map(|field| field.default_value())
            .collect();
        drop(layout);
        Ok(Self {
            inner: ObjectInner::Detached { class, values },
        })
    }

    /// Allocates a flat Immix Java instance directly in `collector`.
    ///
    /// # Errors
    /// Returns an error if layout validation or managed allocation fails.
    pub fn new_in(collector: &GarbageCollector, class: Arc<Class>) -> Result<Self> {
        if let Some(gc) = collector.self_arc() {
            let object = GcObject::try_new_instance(&gc, &class)?;
            Ok(Self {
                inner: ObjectInner::Flat { class, object },
            })
        } else {
            Self::new(class)
        }
    }

    /// Asynchronously allocates a flat Immix Java instance directly in `collector`.
    ///
    /// # Errors
    /// Returns an error if layout validation or managed allocation fails.
    pub async fn new_in_async(collector: &GarbageCollector, class: Arc<Class>) -> Result<Self> {
        if let Some(gc) = collector.self_arc() {
            let object = GcObject::try_new_instance_async(&gc, &class).await?;
            Ok(Self {
                inner: ObjectInner::Flat { class, object },
            })
        } else {
            Self::new(class)
        }
    }

    /// Converts this `Object` into a flat Immix [`GcObject`] (zero-copy when already flat).
    ///
    /// # Errors
    /// Returns an error if flat allocation or field transfer fails.
    pub(crate) fn into_flat(self, gc: &Arc<GarbageCollector>) -> Result<GcObject> {
        match self.inner {
            ObjectInner::Flat { object, .. } => Ok(object),
            ObjectInner::Detached { class, values } => {
                let flat = GcObject::try_new_instance(gc, &class)?;
                {
                    let mut view = flat.as_object_view()?;
                    for (slot, value) in values.into_iter().enumerate() {
                        view.set_value_at_slot(slot, value)?;
                    }
                }
                Ok(flat)
            }
        }
    }

    /// Asynchronously converts this `Object` into a flat Immix [`GcObject`] (zero-copy when already flat).
    ///
    /// # Errors
    /// Returns an error if flat allocation or field transfer fails.
    pub(crate) async fn into_flat_async(self, gc: &Arc<GarbageCollector>) -> Result<GcObject> {
        match self.inner {
            ObjectInner::Flat { object, .. } => Ok(object),
            ObjectInner::Detached { class, values } => {
                let flat = GcObject::try_new_instance_async(gc, &class).await?;
                {
                    let mut view = flat.as_object_view()?;
                    for (slot, value) in values.into_iter().enumerate() {
                        view.set_value_at_slot(slot, value)?;
                    }
                }
                Ok(flat)
            }
        }
    }

    /// Copies instance fields without invoking an infallible allocator.
    ///
    /// # Errors
    /// Returns an error if allocation fails.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(self.clone())
    }

    /// Returns the class of this instance.
    #[must_use]
    pub fn class(&self) -> &Arc<Class> {
        match &self.inner {
            ObjectInner::Flat { class, .. } | ObjectInner::Detached { class, .. } => class,
        }
    }

    /// Reads an already resolved instance slot.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds.
    pub fn value_at_slot(&self, slot: usize) -> Result<Value> {
        match &self.inner {
            ObjectInner::Flat { object, .. } => object.as_object_view()?.value_at_slot(slot),
            ObjectInner::Detached { class, values } => {
                values.get(slot).cloned().ok_or_else(|| FieldNotFound {
                    class_name: class.name().to_owned(),
                    field_name: slot.to_string(),
                })
            }
        }
    }

    /// Writes an already resolved instance slot.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds or value type is incompatible.
    pub fn set_value_at_slot(&mut self, slot: usize, value: Value) -> Result<()> {
        match &mut self.inner {
            ObjectInner::Flat { object, .. } => {
                object.as_object_view()?.set_value_at_slot(slot, value)
            }
            ObjectInner::Detached { class, values } => {
                let target = values.get_mut(slot).ok_or_else(|| FieldNotFound {
                    class_name: class.name().to_owned(),
                    field_name: slot.to_string(),
                })?;
                *target = value;
                Ok(())
            }
        }
    }

    /// Tests Java `Reference.refersTo(target)`.
    ///
    /// # Errors
    /// Returns an error if this class has no referent slot.
    pub fn referent_refers_to(&self, target: &Value) -> Result<bool> {
        match &self.inner {
            ObjectInner::Flat { object, .. } => object.as_object_view()?.referent_refers_to(target),
            ObjectInner::Detached { class, values } => {
                let slot = class.java_reference_field_slot(crate::JavaReferenceField::Referent)?;
                let field = values.get(slot).ok_or_else(|| FieldNotFound {
                    class_name: class.name().to_owned(),
                    field_name: slot.to_string(),
                })?;
                Ok(match (field, target) {
                    (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
                    (Value::Object(None), Value::Object(None)) => true,
                    _ => false,
                })
            }
        }
    }

    fn resolve_detached_slot<K: FieldKey>(
        class: &Arc<Class>,
        accessing_class: &Class,
        key: K,
    ) -> Result<(usize, Arc<Field>)> {
        let object_fields = class.object_field_layout()?;
        let index = crate::gc_object::resolve_instance_field_slot(
            class,
            accessing_class,
            &object_fields,
            key,
        )?;
        let field = object_fields
            .get(index)
            .cloned()
            .ok_or_else(|| FieldNotFound {
                class_name: accessing_class.name().to_owned(),
                field_name: index.to_string(),
            })?;
        Ok((index, field))
    }

    /// Reads a field visible from `class`.
    ///
    /// # Errors
    /// Returns an error if the field is not found.
    pub fn value_in_class<K: FieldKey>(&self, class: &Class, key: K) -> Result<Value> {
        match &self.inner {
            ObjectInner::Flat { object, .. } => object.as_object_view()?.value_in_class(class, key),
            ObjectInner::Detached {
                class: self_class, ..
            } => {
                let (index, _) = Self::resolve_detached_slot(self_class, class, key)?;
                self.value_at_slot(index)
            }
        }
    }

    /// Reads a field by name or slot index.
    ///
    /// # Errors
    /// Returns an error if the field is not found.
    pub fn value<K: FieldKey>(&self, key: K) -> Result<Value> {
        let class = self.class().clone();
        self.value_in_class(&class, key)
    }

    /// Writes a field visible from `class` with type validation.
    ///
    /// # Errors
    /// Returns an error if the field is not found or incompatible.
    pub fn set_value_in_class<S: FieldKey>(
        &mut self,
        class: &Class,
        key: S,
        value: Value,
    ) -> Result<()> {
        match &mut self.inner {
            ObjectInner::Flat { object, .. } => object
                .as_object_view()?
                .set_value_in_class(class, key, value),
            ObjectInner::Detached {
                class: self_class, ..
            } => {
                let (index, field) = Self::resolve_detached_slot(self_class, class, key)?;
                let value = field.checked_value(value)?;
                self.set_value_at_slot(index, value)
            }
        }
    }

    /// Writes a field by name or slot index with type validation.
    ///
    /// # Errors
    /// Returns an error if the field is not found or incompatible.
    pub fn set_value<S: FieldKey>(&mut self, key: S, value: Value) -> Result<()> {
        let class = self.class().clone();
        self.set_value_in_class(&class, key, value)
    }

    /// Writes a field without running `Field::checked_value`.
    ///
    /// # Errors
    /// Returns an error if the field is not found.
    pub fn set_value_unchecked<S: FieldKey>(&mut self, key: S, value: Value) -> Result<()> {
        match &mut self.inner {
            ObjectInner::Flat { object, .. } => {
                object.as_object_view()?.set_value_unchecked(key, value)
            }
            ObjectInner::Detached { class, .. } => {
                let (index, _) = Self::resolve_detached_slot(class, class, key)?;
                self.set_value_at_slot(index, value)
            }
        }
    }

    /// Returns true if two `Object`s refer to the exact same object.
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.inner, &other.inner) {
            (ObjectInner::Flat { object: a, .. }, ObjectInner::Flat { object: b, .. }) => {
                a.ptr_eq(b)
            }
            _ => std::ptr::eq(self, other),
        }
    }

    fn class_value(&self, expected_class_name: &str) -> Result<Value> {
        let class_name = self.class().name();
        if class_name != expected_class_name {
            return Err(InvalidValueType(
                [
                    "Expected class ",
                    expected_class_name,
                    "; found ",
                    class_name,
                ]
                .concat(),
            ));
        }
        self.value("value")
    }

    /// Unboxes `java/lang/Boolean`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Boolean`.
    pub fn as_bool(&self) -> Result<bool> {
        Ok(self.class_value("java/lang/Boolean")?.as_i32()? != 0)
    }

    /// Unboxes `java/lang/Character`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Character`.
    pub fn as_char(&self) -> Result<char> {
        let value = self.class_value("java/lang/Character")?.as_i32()?;
        char::try_from(value.cast_unsigned())
            .map_err(|_| InvalidValueType("Invalid character value".to_owned()))
    }

    /// Unboxes `java/lang/Byte`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_i8(&self) -> Result<i8> {
        let value = self.class_value("java/lang/Byte")?.as_i32()?;
        i8::try_from(value).map_err(|_| InvalidValueType("Invalid byte value".to_owned()))
    }

    /// Unboxes `java/lang/Byte` as `u8`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_u8(&self) -> Result<u8> {
        Ok(self.as_i8()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Short`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_i16(&self) -> Result<i16> {
        let value = self.class_value("java/lang/Short")?.as_i32()?;
        i16::try_from(value).map_err(|_| InvalidValueType("Invalid short value".to_owned()))
    }

    /// Unboxes `java/lang/Short` as `u16`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_u16(&self) -> Result<u16> {
        Ok(self.as_i16()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Integer`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_i32(&self) -> Result<i32> {
        self.class_value("java/lang/Integer")?.as_i32()
    }

    /// Unboxes `java/lang/Integer` as `u32`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_u32(&self) -> Result<u32> {
        Ok(self.as_i32()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Long`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_i64(&self) -> Result<i64> {
        self.class_value("java/lang/Long")?.as_i64()
    }

    /// Unboxes `java/lang/Long` as `u64`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_u64(&self) -> Result<u64> {
        Ok(self.as_i64()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Long` as `isize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    #[expect(clippy::cast_possible_truncation)]
    pub fn as_isize(&self) -> Result<isize> {
        Ok(self.as_i64()? as isize)
    }

    /// Unboxes `java/lang/Long` as `usize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    #[expect(clippy::cast_possible_truncation)]
    pub fn as_usize(&self) -> Result<usize> {
        Ok(self.as_u64()? as usize)
    }

    /// Unboxes `java/lang/Float`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Float`.
    pub fn as_f32(&self) -> Result<f32> {
        self.class_value("java/lang/Float")?.as_f32()
    }

    /// Unboxes `java/lang/Double`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Double`.
    pub fn as_f64(&self) -> Result<f64> {
        self.class_value("java/lang/Double")?.as_f64()
    }

    /// Extracts a Rust `String` from a `java/lang/String`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/String`.
    pub fn as_string(&self) -> Result<String> {
        match &self.inner {
            ObjectInner::Flat { object, .. } => object.as_object_view()?.as_string(),
            ObjectInner::Detached { class, .. } => {
                let value = self.class_value("java/lang/String")?;
                let Value::Object(Some(backing)) = value else {
                    return Err(InvalidValueType(
                        "Expected an object field value".to_owned(),
                    ));
                };
                match backing.as_reference()? {
                    FlatReference::ByteArray(bytes) => {
                        let coder = self.value("coder")?.as_i32()?;
                        if coder == 0 {
                            Ok(bytes
                                .iter()
                                .map(|&byte| char::from(byte.cast_unsigned()))
                                .collect())
                        } else {
                            let (chunks, remainder) = bytes.as_chunks::<2>();
                            if !remainder.is_empty() {
                                return Err(ParseError("Invalid UTF-16 byte length".to_owned()));
                            }
                            let code_units: Vec<u16> = chunks
                                .iter()
                                .map(|&[first, second]| {
                                    u16::from_ne_bytes([
                                        first.cast_unsigned(),
                                        second.cast_unsigned(),
                                    ])
                                })
                                .collect();
                            String::from_utf16(&code_units)
                                .map_err(|error| ParseError(error.to_string()))
                        }
                    }
                    FlatReference::CharArray(chars) => {
                        String::from_utf16(chars).map_err(|error| ParseError(error.to_string()))
                    }
                    _ => {
                        if class.class_file().version <= JAVA_8 {
                            Err(InvalidValueType("Expected a char array value".to_owned()))
                        } else {
                            Err(InvalidValueType("Expected a byte array value".to_owned()))
                        }
                    }
                }
            }
        }
    }
}

impl Debug for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            ObjectInner::Flat { object, .. } => {
                if let Ok(view) = object.as_object_view() {
                    Debug::fmt(&view, f)
                } else {
                    write!(f, "Object({})", self.class().name())
                }
            }
            ObjectInner::Detached { class, values } => {
                write!(f, "Object({})", class.name())?;
                let object_fields = class.object_field_layout().map_err(|_| std::fmt::Error)?;
                if !object_fields.is_empty() {
                    writeln!(f)?;
                }
                for (index, field) in object_fields.iter().enumerate() {
                    let name = field.name();
                    let value = values.get(index).ok_or(std::fmt::Error)?;
                    writeln!(f, "  {name}={value}")?;
                }
                Ok(())
            }
        }
    }
}

impl Display for Object {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let class_name = self.class().name();
        match class_name {
            "java/lang/Boolean" => match self.as_bool() {
                Ok(value) => write!(f, "Boolean({value})"),
                Err(error) => write!(f, "Boolean({error:?})"),
            },
            "java/lang/Character" => match self.as_char() {
                Ok(value) => write!(f, "Character('{value}')"),
                Err(error) => write!(f, "Character({error:?})"),
            },
            "java/lang/Byte" => match self.as_i8() {
                Ok(value) => write!(f, "Byte({value})"),
                Err(error) => write!(f, "Byte({error:?})"),
            },
            "java/lang/Short" => match self.as_i16() {
                Ok(value) => write!(f, "Short({value})"),
                Err(error) => write!(f, "Short({error:?})"),
            },
            "java/lang/Integer" => match self.as_i32() {
                Ok(value) => write!(f, "Integer({value})"),
                Err(error) => write!(f, "Integer({error:?})"),
            },
            "java/lang/Long" => match self.as_i64() {
                Ok(value) => write!(f, "Long({value})"),
                Err(error) => write!(f, "Long({error:?})"),
            },
            "java/lang/Float" => match self.as_f32() {
                Ok(value) => write!(f, "Float({value})"),
                Err(error) => write!(f, "Float({error:?})"),
            },
            "java/lang/Double" => match self.as_f64() {
                Ok(value) => write!(f, "Double({value})"),
                Err(error) => write!(f, "Double({error:?})"),
            },
            "java/lang/String" => match self.as_string() {
                Ok(value) => write!(f, "String(\"{value}\")"),
                Err(error) => write!(f, "String({error:?})"),
            },
            "java/lang/Class" => match self.value("name") {
                Ok(value) => match value.as_string() {
                    Ok(value) => write!(f, "Class({value})"),
                    Err(error) => write!(f, "Class({error:?})"),
                },
                Err(error) => write!(f, "Class({error:?})"),
            },
            _ => write!(f, "Object(class {class_name})"),
        }
    }
}

impl Hash for Object {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.inner {
            ObjectInner::Flat { object, .. } => {
                if let Ok(view) = object.as_object_view() {
                    view.hash(state);
                }
            }
            ObjectInner::Detached { class, values } => {
                class.name().hash(state);
                for value in values {
                    value.hash(state);
                }
            }
        }
    }
}

impl PartialEq for Object {
    fn eq(&self, other: &Self) -> bool {
        if self.ptr_eq(other) {
            return true;
        }
        if self.class().name() != other.class().name() {
            return false;
        }
        match (&self.inner, &other.inner) {
            (ObjectInner::Flat { object: a, .. }, ObjectInner::Flat { object: b, .. }) => {
                let (Ok(va), Ok(vb)) = (a.as_object_view(), b.as_object_view()) else {
                    return false;
                };
                let mut visited = AHashSet::new();
                va.equal_with_visited(&vb, &mut visited)
            }
            (ObjectInner::Detached { values: a, .. }, ObjectInner::Detached { values: b, .. }) => {
                a == b
            }
            _ => {
                let Ok(layout) = self.class().instance_layout() else {
                    return false;
                };
                for slot in 0..layout.fields.len() {
                    if self.value_at_slot(slot).ok() != other.value_at_slot(slot).ok() {
                        return false;
                    }
                }
                true
            }
        }
    }
}

impl Eq for Object {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Reference, runtime};
    use ristretto_classfile::JavaStr;

    fn test_ref(collector: &Arc<GarbageCollector>, reference: impl Into<Reference>) -> Value {
        Value::new_object(collector, reference.into())
    }

    async fn load_class(class: &str) -> Result<Arc<Class>> {
        let (_java_home, _java_version, class_loader) = runtime::default_class_loader().await?;
        class_loader.load(JavaStr::try_from_str(class)?).await
    }

    #[tokio::test]
    async fn test_new_flat_object_fields_and_unboxing() -> Result<()> {
        let gc = GarbageCollector::new();
        let class = load_class("java.lang.Integer").await?;
        let mut obj = Object::new_in(&gc, class)?;
        obj.set_value("value", Value::Int(42))?;
        assert_eq!(obj.as_i32()?, 42);
        let val = Value::try_from_object(&gc, obj)?;
        assert_eq!(val.as_i32()?, 42);
        assert_eq!(val.to_string(), "Integer(42)");
        Ok(())
    }

    #[tokio::test]
    async fn rejected_field_stores_preserve_values_in_detached_and_flat_objects() -> Result<()> {
        let gc = GarbageCollector::new();
        let (_, _, loader) = runtime::default_class_loader().await?;
        let string = loader
            .load(JavaStr::try_from_str("java/lang/String")?)
            .await?;
        let text = Value::try_from_object(&gc, Object::new_in(&gc, string)?)?;
        let elements = test_ref(&gc, vec![97i8, 98]);
        for (name, field, previous, invalid) in [
            ("Integer", "value", Value::Int(97), Value::Long(97)),
            ("Long", "value", Value::Long(1i64 << 40), Value::Double(0.0)),
            ("Float", "value", Value::Float(2.5), Value::Int(2)),
            ("Double", "value", Value::Double(-2.25), Value::Float(-2.25)),
            ("String", "value", elements, Value::Int(0)),
            ("Throwable", "detailMessage", text, Value::Long(0)),
        ] {
            let class = loader
                .load(JavaStr::try_from_str(&format!("java/lang/{name}"))?)
                .await?;
            for mut object in [Object::new(class.clone())?, Object::new_in(&gc, class)?] {
                object.set_value(field, previous.clone())?;
                assert!(
                    matches!(
                        object.set_value(field, invalid.clone()),
                        Err(crate::Error::IllegalAccessError(_))
                    ),
                    "{name}.{field}"
                );
                assert_eq!(object.value(field)?, previous, "{name}.{field}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn boxed_values_keep_equality_and_hash_across_storage_representations() -> Result<()> {
        use std::collections::hash_map::DefaultHasher;

        let gc = GarbageCollector::new();
        let (_, _, loader) = runtime::default_class_loader().await?;
        for (name, field, display) in [
            ("Boolean", Value::Int(1), "Boolean(true)"),
            ("Character", Value::Int(0x03a9), "Character('Ω')"),
            ("Byte", Value::Int(-128), "Byte(-128)"),
            ("Short", Value::Int(-32768), "Short(-32768)"),
            ("Integer", Value::Int(-42), "Integer(-42)"),
            ("Long", Value::Long(i64::MIN), "Long(-9223372036854775808)"),
            ("Float", Value::Float(-1.25), "Float(-1.25)"),
            ("Double", Value::Double(2.5), "Double(2.5)"),
        ] {
            let name = format!("java/lang/{name}");
            let class = loader.load(JavaStr::try_from_str(&name)?).await?;
            let mut detached = Object::new(class.clone())?;
            let mut managed = Object::new_in(&gc, class)?;
            detached.set_value("value", field.clone())?;
            assert_ne!(detached, managed);
            managed.set_value("value", field)?;
            assert_eq!(detached, managed);
            assert_eq!(managed, detached);
            assert!(!detached.ptr_eq(&managed));
            assert!(managed.ptr_eq(&managed.try_clone()?));
            let hash = |object: &Object| {
                let mut state = DefaultHasher::new();
                object.hash(&mut state);
                state.finish()
            };
            assert_eq!(hash(&detached), hash(&managed));
            assert_eq!(managed.to_string(), display);
            assert_eq!(detached.to_string(), display);
            assert_eq!(format!("{managed:?}"), format!("{detached:?}"));
            assert_eq!(Value::try_from_object(&gc, detached)?.to_string(), display);
        }
        Ok(())
    }

    #[tokio::test]
    async fn publishing_a_weak_reference_preserves_referent_identity() -> Result<()> {
        let gc = GarbageCollector::new();
        let (_, _, loader) = runtime::default_class_loader().await?;
        let reference = loader
            .load(JavaStr::try_from_str("java/lang/ref/Reference")?)
            .await?;
        let weak = loader
            .load(JavaStr::try_from_str("java/lang/ref/WeakReference")?)
            .await?;
        let object = loader
            .load(JavaStr::try_from_str("java/lang/Object")?)
            .await?;
        object.finalize_field_layout()?;
        reference.set_parent(Some(object))?;
        reference.finalize_field_layout()?;
        weak.set_parent(Some(reference.clone()))?;
        weak.finalize_field_layout()?;
        let first = test_ref(&gc, vec![42i8]);
        let equal_contents = test_ref(&gc, vec![42i8]);
        let mut detached = Object::new(weak)?;
        assert!(detached.referent_refers_to(&Value::Object(None))?);
        detached.set_value_in_class(&reference, "referent", first.clone())?;
        assert!(detached.referent_refers_to(&first)?);
        assert!(!detached.referent_refers_to(&equal_contents)?);
        let published = detached.into_flat_async(&gc).await?;
        {
            let mut view = published.as_object_view()?;
            assert!(view.referent_refers_to(&first)?);
            assert!(!view.referent_refers_to(&equal_contents)?);
            view.set_value_in_class(&reference, "referent", Value::Object(None))?;
            assert!(!view.referent_refers_to(&first)?);
            assert!(view.referent_refers_to(&Value::Object(None))?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn compact_strings_decode_identically_before_and_after_publication() -> Result<()> {
        let gc = GarbageCollector::new();
        let class = load_class("java/lang/String").await?;
        let utf16_bytes = |text: &str| {
            text.encode_utf16()
                .flat_map(u16::to_ne_bytes)
                .collect::<Vec<_>>()
        };
        for (coder, bytes, expected) in [
            (0, vec![0x00, 0x80, 0xff], Some("\0\u{80}ÿ")),
            (1, utf16_bytes("水🦀"), Some("水🦀")),
            (1, vec![0x61], None),
            (1, 0xd800u16.to_ne_bytes().to_vec(), None),
        ] {
            let mut detached = Object::new(class.clone())?;
            detached.set_value("value", test_ref(&gc, bytes))?;
            detached.set_value("coder", Value::Int(coder))?;
            let before = detached.as_string();
            let after = Value::try_from_object_async(&gc, detached)
                .await?
                .as_string();
            if let Some(text) = expected {
                assert_eq!(before?, text);
                assert_eq!(after?, text);
            } else {
                assert!(matches!(before, Err(ParseError(_))));
                assert!(matches!(after, Err(ParseError(_))));
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn primitive_field_cas_provides_the_witness_for_every_storage_width() -> Result<()> {
        use std::sync::atomic::Ordering;

        let gc = GarbageCollector::new();
        let (_, _, loader) = runtime::default_class_loader().await?;
        for (name, initial, replacement, stored) in [
            ("Boolean", Value::Int(0), Value::Int(3), Value::Int(1)),
            ("Byte", Value::Int(-1), Value::Int(0x80), Value::Int(-128)),
            (
                "Character",
                Value::Int(0xffff),
                Value::Int(-1),
                Value::Int(0xffff),
            ),
            (
                "Short",
                Value::Int(-77),
                Value::Int(0x8001),
                Value::Int(-32767),
            ),
            (
                "Integer",
                Value::Int(-9),
                Value::Int(i32::MAX),
                Value::Int(i32::MAX),
            ),
            (
                "Long",
                Value::Long(i64::MIN),
                Value::Long(-8),
                Value::Long(-8),
            ),
            (
                "Float",
                Value::Float(-0.0),
                Value::Float(4.5),
                Value::Float(4.5),
            ),
            (
                "Double",
                Value::Double(-0.0),
                Value::Double(-8.25),
                Value::Double(-8.25),
            ),
        ] {
            let name = format!("java/lang/{name}");
            let class = loader.load(JavaStr::try_from_str(&name)?).await?;
            let slot = class.field_storage_slot(&class.declared_field("value")?)?;
            let value = Value::try_from_object(&gc, Object::new_in(&gc, class)?)?;
            let mut object = value.as_object_mut()?;
            object.set_value_ordered("value", initial.clone(), Ordering::Release)?;
            let (witness, changed) =
                object.compare_exchange_slot(slot, &Value::Object(None), replacement.clone())?;
            assert!(!changed, "{name}");
            assert_eq!(witness, initial);
            if matches!(initial, Value::Float(_) | Value::Double(_)) {
                let positive_zero = if matches!(initial, Value::Float(_)) {
                    Value::Float(0.0)
                } else {
                    Value::Double(0.0)
                };
                assert!(
                    !object
                        .compare_exchange_slot(slot, &positive_zero, replacement.clone())?
                        .1
                );
            }
            let (witness, changed) = object.compare_exchange_slot(slot, &initial, replacement)?;
            assert!(changed, "{name}");
            assert_eq!(witness, initial);
            assert_eq!(object.value_ordered("value", Ordering::Acquire)?, stored);
            assert!(
                object
                    .compare_exchange_slot(usize::MAX, &stored, stored.clone())
                    .is_err()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn reference_field_cas_uses_object_identity() -> Result<()> {
        let gc = GarbageCollector::new();
        let class = load_class("java/util/concurrent/atomic/AtomicReference").await?;
        let slot = class.field_storage_slot(&class.declared_field("value")?)?;
        let boxed = Value::try_from_object(&gc, Object::new_in(&gc, class)?)?;
        let object = boxed.as_object_ref()?;
        let first = test_ref(&gc, vec![4i32, 7]);
        let copy = test_ref(&gc, vec![4i32, 7]);
        let null = Value::Object(None);
        assert!(object.compare_exchange_slot(slot, &null, first.clone())?.1);
        let (actual, changed) = object.compare_exchange_slot(slot, &copy, null.clone())?;
        assert!(!changed);
        assert_eq!(actual.as_int_vec_ref()?.as_ref(), &[4, 7]);
        assert!(object.compare_exchange_slot(slot, &actual, copy.clone())?.1);
        assert!(!object.compare_exchange_slot(slot, &first, null.clone())?.1);
        assert!(object.compare_exchange_slot(slot, &copy, null)?.1);
        assert!(object.value("value")?.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_string_object_conversion() -> Result<()> {
        let gc = GarbageCollector::new();
        let string_class = load_class("java.lang.String").await?;
        let mut obj = Object::new_in_async(&gc, string_class).await?;
        obj.set_value("value", test_ref(&gc, b"hello".to_vec()))?;
        obj.set_value("coder", Value::Int(0))?;
        assert_eq!(obj.as_string()?, "hello");
        let val = Value::try_from_object_async(&gc, obj).await?;
        assert_eq!(val.as_string()?, "hello");
        Ok(())
    }

    #[tokio::test]
    #[cfg(not(target_family = "wasm"))]
    #[ignore = "requires the Java 8 runtime"]
    async fn test_as_string_java8() -> Result<()> {
        let (_, _, loader) = runtime::version_class_loader(crate::JAVA_8_VERSION).await?;
        let class = loader
            .load(JavaStr::try_from_str("java/lang/String")?)
            .await?;
        let gc = GarbageCollector::new();
        for mut object in [Object::new(class.clone())?, Object::new_in(&gc, class)?] {
            for text in ["", "é\0😀"] {
                let chars: Vec<u16> = text.encode_utf16().collect();
                object.set_value("value", test_ref(&gc, Reference::CharArray(chars)))?;
                assert_eq!(object.as_string()?, text);
            }
            object.set_value("value", test_ref(&gc, Reference::CharArray(vec![0xd800])))?;
            assert!(matches!(object.as_string(), Err(ParseError(_))));
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "covers detached and flat Object Display, Hash, PartialEq, referent_refers_to, and String/Char errors"
    )]
    fn test_object_detached_flat_display_hash_equality_and_java8_string() -> Result<()> {
        use ristretto_classfile::{
            BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags,
            FieldType, Version,
        };
        use std::collections::hash_map::DefaultHasher;

        let make_cls =
            |name: &str, version: Version, fields: &[(&str, &str)]| -> Result<Arc<Class>> {
                let mut cp = ConstantPool::new();
                let this_class = cp.add_class(name)?;
                let mut fvec = Vec::new();
                for &(fname, fdesc) in fields {
                    fvec.push(Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: cp.add_utf8(fname)?,
                        descriptor_index: cp.add_utf8(fdesc)?,
                        field_type: FieldType::parse(fdesc)?,
                        attributes: Vec::new(),
                    });
                }
                let c = Class::from(
                    None,
                    ClassFile {
                        version,
                        access_flags: ClassAccessFlags::PUBLIC,
                        constant_pool: cp,
                        this_class,
                        fields: fvec,
                        ..Default::default()
                    },
                )?;
                c.finalize_field_layout()?;
                Ok(c)
            };

        let gc = GarbageCollector::new();
        let simple_cls = make_cls("SimpleObj", Version::Java21 { minor: 0 }, &[("x", "I")])?;
        let other_cls = make_cls("OtherObj", Version::Java21 { minor: 0 }, &[("x", "I")])?;

        // Detached set_value, PartialEq, Hash, Display, and wrong-class error.
        let mut d1 = Object::new(simple_cls.clone())?;
        let mut d2 = Object::new(simple_cls.clone())?;
        d1.set_value("x", Value::Int(5))?;
        d2.set_value("x", Value::Int(5))?;
        assert_eq!(d1, d2);
        assert!(d1.as_bool().is_err());
        assert_ne!(d1, Object::new(other_cls)?);

        // Flat vs Flat PartialEq, ptr_eq fast path, and Hash.
        let f1 = Object::new_in(&gc, simple_cls.clone())?;
        let f2 = Object::new_in(&gc, simple_cls)?;
        assert_eq!(f1, f1);
        assert_eq!(f1, f2);
        let mut h = DefaultHasher::new();
        f1.hash(&mut h);
        d1.hash(&mut h);

        // referent_refers_to on both Flat and Detached Reference instances.
        let ref_cls = make_cls(
            "java/lang/ref/Reference",
            Version::Java21 { minor: 0 },
            &[("referent", "Ljava/lang/Object;")],
        )?;
        let det_ref = Object::new(ref_cls.clone())?;
        assert!(det_ref.referent_refers_to(&Value::Object(None))?);
        assert!(!det_ref.referent_refers_to(&Value::Int(1))?);
        let flat_ref = Object::new_in(&gc, ref_cls)?;
        assert!(flat_ref.referent_refers_to(&Value::Object(None))?);

        // Invalid surrogate char error.
        let char_cls = make_cls(
            "java/lang/Character",
            Version::Java21 { minor: 0 },
            &[("value", "C")],
        )?;
        let mut bad_char = Object::new(char_cls)?;
        bad_char.set_value("value", Value::Int(0xD800))?;
        assert!(bad_char.as_char().is_err());

        // Java 8 & Java 21 synthetic String (valid CharArray, invalid UTF-16, non-object value, wrong array).
        let int_arr = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Int,
            2,
        )?));
        let j8_str_cls = make_cls(
            "java/lang/String",
            Version::Java8 { minor: 0 },
            &[("value", "Ljava/lang/Object;")],
        )?;
        let mut j8_str = Object::new(j8_str_cls)?;
        assert!(j8_str.as_string().is_err());
        j8_str.set_value(
            "value",
            test_ref(
                &gc,
                Reference::CharArray(vec![u16::from(b'h'), u16::from(b'i')]),
            ),
        )?;
        assert_eq!(j8_str.as_string()?, "hi");
        assert_eq!(format!("{j8_str}"), "String(\"hi\")");
        j8_str.set_value("value", test_ref(&gc, Reference::CharArray(vec![0xD800])))?;
        assert!(j8_str.as_string().is_err());
        j8_str.set_value("value", int_arr.clone())?;
        assert!(j8_str.as_string().is_err());

        let j21_str_cls = make_cls(
            "java/lang/String",
            Version::Java21 { minor: 0 },
            &[("value", "Ljava/lang/Object;")],
        )?;
        let mut j21_str = Object::new(j21_str_cls)?;
        j21_str.set_value("value", int_arr)?;
        assert!(j21_str.as_string().is_err());

        // Display error branches for all boxed wrapper classes + Class with missing/bad name.
        for wrapper in [
            "java/lang/Boolean",
            "java/lang/Character",
            "java/lang/Byte",
            "java/lang/Short",
            "java/lang/Integer",
            "java/lang/Long",
            "java/lang/Float",
            "java/lang/Double",
            "java/lang/String",
            "java/lang/Class",
        ] {
            let empty_cls = make_cls(wrapper, Version::Java21 { minor: 0 }, &[])?;
            let inst = Object::new(empty_cls)?;
            assert_ne!(format!("{inst}"), "");
        }
        let bad_class_cls = make_cls(
            "java/lang/Class",
            Version::Java21 { minor: 0 },
            &[("name", "I")],
        )?;
        let bad_class_obj = Object::new(bad_class_cls)?;
        assert!(format!("{bad_class_obj}").starts_with("Class("));

        // Detached referent_refers_to with non-null object match & mismatch, set_value_unchecked,
        // UTF-16 odd/invalid detached String, Byte/Short out-of-range, Hash & PartialEq (flat vs detached).
        let det_ref_cls = make_cls(
            "java/lang/ref/Reference",
            Version::Java21 { minor: 0 },
            &[("referent", "Ljava/lang/Object;")],
        )?;
        let mut det_ref2 = Object::new(Arc::clone(&det_ref_cls))?;
        let target_a = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            2,
        )?));
        let target_b = Value::Object(Some(GcObject::try_new_primitive_array(
            &gc,
            &BaseType::Byte,
            2,
        )?));
        det_ref2.set_value_unchecked("referent", target_a.clone())?;
        assert!(det_ref2.referent_refers_to(&target_a)?);
        assert!(!det_ref2.referent_refers_to(&target_b)?);

        let str21_det_cls = make_cls(
            "java/lang/String",
            Version::Java21 { minor: 0 },
            &[("value", "[B"), ("coder", "B")],
        )?;
        let mut det_s21 = Object::new(Arc::clone(&str21_det_cls))?;
        det_s21.set_value(
            "value",
            test_ref(&gc, Reference::ByteArray(vec![1i8, 2, 3])),
        )?;
        det_s21.set_value("coder", Value::Int(1))?;
        assert!(det_s21.as_string().is_err());
        let bad_u16 = 0xD800u16.to_ne_bytes().map(u8::cast_signed).to_vec();
        det_s21.set_value("value", test_ref(&gc, Reference::ByteArray(bad_u16)))?;
        assert!(det_s21.as_string().is_err());

        let byte_oob_cls = make_cls(
            "java/lang/Byte",
            Version::Java21 { minor: 0 },
            &[("value", "I")],
        )?;
        let mut byte_oob = Object::new(byte_oob_cls)?;
        byte_oob.set_value("value", Value::Int(999))?;
        assert!(byte_oob.as_i8().is_err());
        let short_oob_cls = make_cls(
            "java/lang/Short",
            Version::Java21 { minor: 0 },
            &[("value", "I")],
        )?;
        let mut short_oob = Object::new(short_oob_cls)?;
        short_oob.set_value("value", Value::Int(999_999))?;
        assert!(short_oob.as_i16().is_err());

        // PartialEq & Hash across flat vs detached, same/different fields, and ptr_eq.
        let pair_cls = make_cls("PairObj", Version::Java21 { minor: 0 }, &[("a", "I")])?;
        let mut flat_pair = Object::new_in(&gc, Arc::clone(&pair_cls))?;
        let mut det_pair = Object::new(Arc::clone(&pair_cls))?;
        flat_pair.set_value("a", Value::Int(7))?;
        det_pair.set_value("a", Value::Int(7))?;
        assert_eq!(flat_pair, det_pair);
        assert!(!flat_pair.ptr_eq(&det_pair));
        det_pair.set_value("a", Value::Int(8))?;
        assert_ne!(flat_pair, det_pair);
        assert_ne!(flat_pair, bad_class_obj);
        let mut h = DefaultHasher::new();
        flat_pair.hash(&mut h);
        det_pair.hash(&mut h);
        let _ = format!("{flat_pair:?} {det_pair:?}");
        Ok(())
    }
}
