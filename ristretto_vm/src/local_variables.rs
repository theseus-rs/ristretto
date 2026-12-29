use crate::Error::{InvalidLocalVariable, InvalidLocalVariableIndex};
use crate::Result;
use ristretto_classloader::{GcObject, Value};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use std::fmt::Display;
use std::sync::Arc;

/// Unrooted 16-byte `Copy` JVM frame slot value used inside interpreter locals and operand stacks.
///
/// While a `FrameState` resides in `JavaStack`, liveness is tracked directly by the thread's
/// registered `FrameRootScanner` — eliminating all atomic `GlobalRoots` refcounting on `aload`,
/// `astore`, `dup`, `pop`, `swap`, branches, field/array access, and sync calls/returns.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FrameValue {
    Unused,
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Object(HeapRef),
}

impl FrameValue {
    #[inline]
    #[must_use]
    pub(crate) const fn is_category_1(self) -> bool {
        !matches!(self, Self::Long(_) | Self::Double(_))
    }

    #[inline]
    #[must_use]
    pub(crate) const fn is_wide(self) -> bool {
        matches!(self, Self::Long(_) | Self::Double(_))
    }

    #[inline]
    #[must_use]
    pub(crate) fn from_value(value: &Value) -> Self {
        match value {
            Value::Int(v) => Self::Int(*v),
            Value::Long(v) => Self::Long(*v),
            Value::Float(v) => Self::Float(*v),
            Value::Double(v) => Self::Double(*v),
            Value::Object(Some(o)) => Self::Object(o.heap_ref()),
            Value::Object(None) => Self::Object(HeapRef::NULL),
            Value::Unused => Self::Unused,
        }
    }

    #[inline]
    #[must_use]
    pub(crate) fn into_value(
        self,
        gc: Option<&Arc<GarbageCollector>>,
        pinned: Option<GcObject>,
    ) -> Value {
        match self {
            Self::Unused => Value::Unused,
            Self::Int(v) => Value::Int(v),
            Self::Long(v) => Value::Long(v),
            Self::Float(v) => Value::Float(v),
            Self::Double(v) => Value::Double(v),
            Self::Object(href) => {
                if href.is_null() {
                    Value::Object(None)
                } else if let Some(obj) = pinned {
                    Value::Object(Some(obj))
                } else if let Some(gc) = gc {
                    Value::Object(GcObject::from_heap_ref_rooted(gc, href))
                } else {
                    Value::Object(None)
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn format_for_error(
        self,
        gc: Option<&Arc<GarbageCollector>>,
        pinned: Option<&GcObject>,
    ) -> String {
        match self {
            Self::Unused => "unused".to_owned(),
            Self::Int(v) => format!("int({v})"),
            Self::Long(v) => format!("long({v})"),
            Self::Float(v) => format!("float({v})"),
            Self::Double(v) => format!("double({v})"),
            Self::Object(href) => {
                if href.is_null() {
                    "Object(null)".to_owned()
                } else if let Some(obj) = pinned {
                    format!("Object({obj})")
                } else if let Some(gc) = gc
                    && let Some(obj) = GcObject::from_heap_ref_rooted(gc, href)
                {
                    format!("Object({obj})")
                } else {
                    "Object(<managed>)".to_owned()
                }
            }
        }
    }
}

/// Keep allocation and value formatting out of the local-access fast path.
#[cold]
#[inline(never)]
fn invalid_type(
    expected: &str,
    value: FrameValue,
    gc: Option<&Arc<GarbageCollector>>,
    pinned: Option<&GcObject>,
) -> crate::Error {
    InvalidLocalVariable {
        expected: expected.to_owned(),
        actual: value.format_for_error(gc, pinned),
    }
}

/// Represents the local variables in a frame.
#[derive(Clone, Debug)]
pub struct LocalVariables {
    locals: Vec<FrameValue>,
    gc: Option<Arc<GarbageCollector>>,
    /// Present (`Some`) in standalone tests & leased `ActiveFrame`s (1-to-1 parallel with `locals`).
    /// Absent (`None`) while inside `JavaStack` on a thread with an active `FrameRootScanner`.
    pinned: Option<Vec<Option<GcObject>>>,
}

impl LocalVariables {
    /// Create a new local variables
    pub fn new(locals: Vec<Value>) -> Self {
        let mut frame_locals = Vec::with_capacity(locals.len());
        let mut pinned = Vec::with_capacity(locals.len());
        let mut gc = None;
        for value in locals {
            frame_locals.push(FrameValue::from_value(&value));
            let obj = match value {
                Value::Object(Some(o)) => {
                    if gc.is_none() {
                        gc = o.collector().upgrade();
                    }
                    Some(o)
                }
                _ => None,
            };
            pinned.push(obj);
        }
        Self {
            locals: frame_locals,
            gc,
            pinned: Some(pinned),
        }
    }

    /// Create a new local variables with a maximum size.
    pub fn with_max_size(max_size: usize) -> Self {
        Self {
            locals: vec![FrameValue::Unused; max_size],
            gc: None,
            pinned: Some(vec![None; max_size]),
        }
    }

    #[inline]
    pub(crate) fn is_unpinned_sync(&self) -> bool {
        self.pinned.is_none()
    }

    #[inline]
    pub(crate) fn raw_slots_mut(&mut self) -> &mut [FrameValue] {
        debug_assert!(self.pinned.is_none());
        &mut self.locals
    }

    /// Zero-refcount, zero-allocation refill directly from a caller operand-stack slice.
    #[inline]
    pub(crate) fn reset_from_slice_unpinned(
        &mut self,
        args: &[FrameValue],
        max_size: usize,
        has_wide_params: bool,
    ) -> usize {
        debug_assert!(self.pinned.is_none());
        if self.locals.capacity() > max_size.saturating_mul(4).max(16) {
            self.locals.clear();
            self.locals.shrink_to(max_size);
        }
        if !has_wide_params && args.len() <= max_size {
            self.locals.clear();
            self.locals.extend_from_slice(args);
            self.locals.resize(max_size, FrameValue::Unused);
            return args.len();
        }
        self.locals.clear();
        self.locals.reserve(max_size);
        for &fv in args {
            let wide = fv.is_wide();
            self.locals.push(fv);
            if wide {
                self.locals.push(FrameValue::Unused);
            }
        }
        let parameter_slots = self.locals.len();
        if parameter_slots < max_size {
            self.locals.resize(max_size, FrameValue::Unused);
        }
        parameter_slots
    }

    /// Bind to `gc` and switch into zero-refcount sync mode (roots scanned by `FrameRootScanner`).
    /// Returns any previously pinned handles so the caller can drop them outside stack locks.
    #[inline]
    pub(crate) fn unpin_for_sync(
        &mut self,
        gc: &Arc<GarbageCollector>,
    ) -> Option<Vec<Option<GcObject>>> {
        if self.gc.as_ref().is_none_or(|cur| !Arc::ptr_eq(cur, gc)) {
            self.gc = Some(Arc::clone(gc));
        }
        self.pinned.take()
    }

    /// Pin every non-null reference slot into `GlobalRoots` before leasing outside `JavaStack`.
    #[inline]
    pub(crate) fn pin(&mut self, gc: &Arc<GarbageCollector>) {
        if self.gc.as_ref().is_none_or(|cur| !Arc::ptr_eq(cur, gc)) {
            self.gc = Some(Arc::clone(gc));
        }
        if self.pinned.is_none() {
            let mut pinned = Vec::with_capacity(self.locals.len());
            for &slot in &self.locals {
                let obj = match slot {
                    FrameValue::Object(href) if !href.is_null() => {
                        GcObject::from_heap_ref_rooted(gc, href)
                    }
                    _ => None,
                };
                pinned.push(obj);
            }
            self.pinned = Some(pinned);
        }
    }

    /// Detach pinned roots after returning to `JavaStack`, returning them to drop unlocked.
    #[inline]
    pub(crate) fn take_pinned(&mut self) -> Option<Vec<Option<GcObject>>> {
        self.pinned.take()
    }

    /// Visit every non-null managed reference held in these local slots (called by `FrameRootScanner`).
    #[inline]
    pub(crate) fn visit_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        for &slot in &self.locals {
            if let FrameValue::Object(href) = slot
                && !href.is_null()
            {
                visitor(href.0);
            }
        }
    }

    /// Refill reusable local storage in JVM slot order, including wide-value placeholders.
    #[inline]
    pub(crate) fn reset(
        &mut self,
        parameters: impl IntoIterator<Item = Value>,
        max_size: usize,
    ) -> usize {
        self.locals.clear();
        if self.locals.capacity() > max_size.saturating_mul(4).max(16) {
            self.locals.shrink_to(max_size);
        }
        self.locals.reserve(max_size);
        if let Some(pinned) = &mut self.pinned {
            pinned.clear();
            if pinned.capacity() > max_size.saturating_mul(4).max(16) {
                pinned.shrink_to(max_size);
            }
            pinned.reserve(max_size);
            for value in parameters {
                let fv = FrameValue::from_value(&value);
                let wide = fv.is_wide();
                let obj = match value {
                    Value::Object(Some(o)) => {
                        if self.gc.is_none() {
                            self.gc = o.collector().upgrade();
                        }
                        Some(o)
                    }
                    _ => None,
                };
                self.locals.push(fv);
                pinned.push(obj);
                if wide {
                    self.locals.push(FrameValue::Unused);
                    pinned.push(None);
                }
            }
            let parameter_slots = self.locals.len();
            if parameter_slots < max_size {
                self.locals.resize(max_size, FrameValue::Unused);
                pinned.resize(max_size, None);
            }
            parameter_slots
        } else {
            for value in parameters {
                let fv = FrameValue::from_value(&value);
                let wide = fv.is_wide();
                self.locals.push(fv);
                if wide {
                    self.locals.push(FrameValue::Unused);
                }
            }
            let parameter_slots = self.locals.len();
            if parameter_slots < max_size {
                self.locals.resize(max_size, FrameValue::Unused);
            }
            parameter_slots
        }
    }

    /// Zero-refcount refill from caller `FrameValue` arguments inside sync `push_interpreted`.
    #[inline]
    pub(crate) fn reset_frame_values(
        &mut self,
        parameters: impl IntoIterator<Item = FrameValue>,
        max_size: usize,
    ) -> usize {
        debug_assert!(self.pinned.is_none());
        self.locals.clear();
        if self.locals.capacity() > max_size.saturating_mul(4).max(16) {
            self.locals.shrink_to(max_size);
        }
        self.locals.reserve(max_size);
        for fv in parameters {
            let wide = fv.is_wide();
            self.locals.push(fv);
            if wide {
                self.locals.push(FrameValue::Unused);
            }
        }
        let parameter_slots = self.locals.len();
        if parameter_slots < max_size {
            self.locals.resize(max_size, FrameValue::Unused);
        }
        parameter_slots
    }

    pub(crate) fn clear(&mut self) {
        self.locals.clear();
        if let Some(pinned) = &mut self.pinned {
            pinned.clear();
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.locals.capacity()
    }

    /// Borrow the raw `FrameValue` locals slice for zero-copy Register-VM entry.
    #[inline]
    pub(crate) fn as_frame_slice(&self) -> &[FrameValue] {
        &self.locals
    }

    /// Overwrite locals directly from a Register-VM register slice while in unpinned sync mode.
    #[inline]
    pub(crate) fn overwrite_from_frame_slice(&mut self, values: &[FrameValue]) {
        self.locals.clear();
        self.locals.extend_from_slice(values);
        if let Some(pinned) = &mut self.pinned {
            pinned.clear();
            if let Some(gc) = &self.gc {
                for &slot in values {
                    let obj = match slot {
                        FrameValue::Object(href) if !href.is_null() => {
                            GcObject::from_heap_ref_rooted(gc, href)
                        }
                        _ => None,
                    };
                    pinned.push(obj);
                }
            } else {
                pinned.resize(values.len(), None);
            }
        }
    }

    #[inline]
    fn pinned_ref(&self, index: usize) -> Option<&GcObject> {
        self.pinned
            .as_ref()
            .and_then(|p| p.get(index))
            .and_then(Option::as_ref)
    }

    /// Zero-refcount read of a raw `FrameValue` slot.
    #[inline]
    pub(crate) fn get_frame_value(&self, index: usize) -> Result<FrameValue> {
        let Some(value) = self.locals.get(index).copied() else {
            return Err(InvalidLocalVariableIndex(index));
        };
        Ok(value)
    }

    /// Zero-refcount read of a reference slot as a `Copy` [`HeapRef`].
    #[inline]
    pub(crate) fn get_heap_ref(&self, index: usize) -> Result<HeapRef> {
        match self.locals.get(index).copied() {
            Some(FrameValue::Object(href)) => Ok(href),
            Some(value) => Err(invalid_type(
                "object",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Zero-refcount write of a raw `FrameValue` slot (also keeps `pinned` in sync when leased).
    #[inline]
    pub(crate) fn set_frame_value(&mut self, index: usize, value: FrameValue) -> Result<()> {
        if index >= self.locals.capacity() {
            return Err(InvalidLocalVariableIndex(index));
        }
        if let Some(local) = self.locals.get_mut(index) {
            *local = value;
        }
        if self.pinned.is_some() {
            self.sync_pinned_slot(index, value);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn sync_pinned_slot(&mut self, index: usize, value: FrameValue) {
        let obj = match value {
            FrameValue::Object(href) if !href.is_null() => self
                .gc
                .as_ref()
                .and_then(|gc| GcObject::from_heap_ref_rooted(gc, href)),
            _ => None,
        };
        if let Some(pinned) = &mut self.pinned
            && let Some(slot) = pinned.get_mut(index)
        {
            *slot = obj;
        }
    }

    /// Get a value from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found.
    #[inline]
    pub fn get(&self, index: usize) -> Result<Value> {
        let Some(&value) = self.locals.get(index) else {
            return Err(InvalidLocalVariableIndex(index));
        };
        Ok(value.into_value(self.gc.as_ref(), self.pinned_ref(index).cloned()))
    }

    /// Get an int from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not an int.
    #[inline]
    pub fn get_int(&self, index: usize) -> Result<i32> {
        match self.locals.get(index).copied() {
            Some(FrameValue::Int(value)) => Ok(value),
            Some(value) => Err(invalid_type(
                "int",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Increment an int in place with JVM wrapping semantics and a single slot/type check.
    #[inline]
    pub(crate) fn increment_int(&mut self, index: usize, increment: i32) -> Result<()> {
        match self.locals.get_mut(index) {
            Some(FrameValue::Int(value)) => {
                *value = value.wrapping_add(increment);
                Ok(())
            }
            Some(&mut value) => Err(invalid_type(
                "int",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Get a long from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a long.
    #[inline]
    pub fn get_long(&self, index: usize) -> Result<i64> {
        match self.locals.get(index).copied() {
            Some(FrameValue::Long(value)) => Ok(value),
            Some(value) => Err(invalid_type(
                "long",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Get a float from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a float.
    #[inline]
    pub fn get_float(&self, index: usize) -> Result<f32> {
        match self.locals.get(index).copied() {
            Some(FrameValue::Float(value)) => Ok(value),
            Some(value) => Err(invalid_type(
                "float",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Get a double from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a double.
    #[inline]
    pub fn get_double(&self, index: usize) -> Result<f64> {
        match self.locals.get(index).copied() {
            Some(FrameValue::Double(value)) => Ok(value),
            Some(value) => Err(invalid_type(
                "double",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Get a null or object from the local variables.
    ///
    /// # Errors
    ///
    /// if the local variable at the given index was not found or if the value is not a null or
    /// object.
    #[inline]
    pub fn get_object(&self, index: usize) -> Result<Option<GcObject>> {
        match self.locals.get(index).copied() {
            Some(FrameValue::Object(href)) => {
                if href.is_null() {
                    Ok(None)
                } else if let Some(obj) = self.pinned_ref(index) {
                    Ok(Some(obj.clone()))
                } else {
                    Ok(self
                        .gc
                        .as_ref()
                        .and_then(|gc| GcObject::from_heap_ref_rooted(gc, href)))
                }
            }
            Some(value) => Err(invalid_type(
                "object",
                value,
                self.gc.as_ref(),
                self.pinned_ref(index),
            )),
            None => Err(InvalidLocalVariableIndex(index)),
        }
    }

    /// Set a value in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds.
    #[inline]
    pub fn set(&mut self, index: usize, value: Value) -> Result<()> {
        if index >= self.locals.capacity() {
            return Err(InvalidLocalVariableIndex(index));
        }
        let fv = FrameValue::from_value(&value);
        if let Some(local) = self.locals.get_mut(index) {
            *local = fv;
        }
        if let Some(pinned) = &mut self.pinned {
            let obj = match value {
                Value::Object(Some(o)) => {
                    if self.gc.is_none() {
                        self.gc = o.collector().upgrade();
                    }
                    Some(o)
                }
                _ => None,
            };
            if let Some(slot) = pinned.get_mut(index) {
                *slot = obj;
            }
        }
        Ok(())
    }

    /// Set an int in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not an int.
    #[inline]
    pub fn set_int(&mut self, index: usize, value: i32) -> Result<()> {
        self.set_frame_value(index, FrameValue::Int(value))
    }

    /// Set a long in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a long.
    #[inline]
    pub fn set_long(&mut self, index: usize, value: i64) -> Result<()> {
        self.set_frame_value(index, FrameValue::Long(value))
    }

    /// Set a float in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a float.
    #[inline]
    pub fn set_float(&mut self, index: usize, value: f32) -> Result<()> {
        self.set_frame_value(index, FrameValue::Float(value))
    }

    /// Set a double in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a double.
    #[inline]
    pub fn set_double(&mut self, index: usize, value: f64) -> Result<()> {
        self.set_frame_value(index, FrameValue::Double(value))
    }

    /// Set a null or object in the local variables.
    ///
    /// # Errors
    ///
    /// if the index is out of bounds or if the value is not a null or object.
    #[inline]
    pub fn set_object(&mut self, index: usize, value: Option<GcObject>) -> Result<()> {
        self.set(index, Value::Object(value))
    }

    /// Get the length of the local variables.
    pub fn len(&self) -> usize {
        self.locals
            .iter()
            .enumerate()
            .rev()
            .find(|&(_, value)| !matches!(value, FrameValue::Unused))
            .map_or(0, |(index, _)| index + 1)
    }

    /// Check if the local variables are empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Display for LocalVariables {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut locals = Vec::new();
        for (index, &local) in self.locals.iter().enumerate() {
            let value = local.format_for_error(self.gc.as_ref(), self.pinned_ref(index));
            let chars: Vec<char> = value.chars().collect();
            if chars.len() > 100 {
                let mut value = chars.iter().take(97).collect::<String>();
                value.push_str("...");
                locals.push(value);
            } else {
                locals.push(value);
            }
        }
        write!(f, "[{}]", locals.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;

    #[test]
    fn test_get() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set(0, Value::Int(42))?;
        let value = locals.get(0)?.as_i32()?;
        assert_eq!(value, 42);
        Ok(())
    }

    #[test]
    fn test_get_invalid_index() {
        let locals = LocalVariables::with_max_size(0);
        assert!(matches!(locals.get(0), Err(InvalidLocalVariableIndex(0))));
    }

    #[test]
    fn test_get_int() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set(0, Value::Int(42))?;
        assert_eq!(locals.get_int(0)?, 42);
        Ok(())
    }

    #[test]
    fn test_get_int_invalid_index() {
        let locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.get_int(0),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_get_int_invalid_type() {
        let locals = LocalVariables::with_max_size(1);
        assert!(matches!(
            locals.get_int(0),
            Err(InvalidLocalVariable {
                expected,
                actual
            }) if expected == "int" && actual == "unused"
        ));
    }

    #[test]
    fn test_get_long() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set(0, Value::Long(42))?;
        assert_eq!(locals.get_long(0)?, 42);
        Ok(())
    }

    #[test]
    fn test_get_long_invalid_index() {
        let locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.get_long(0),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_get_long_invalid_type() {
        let locals = LocalVariables::with_max_size(1);
        assert!(matches!(
            locals.get_long(0),
            Err(InvalidLocalVariable {
                expected,
                actual
            }) if expected == "long" && actual == "unused"
        ));
    }

    #[test]
    fn test_get_float() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set(0, Value::Float(42.1))?;
        let value = locals.get_float(0)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_get_float_invalid_index() {
        let locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.get_float(0),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_get_float_invalid_type() {
        let locals = LocalVariables::with_max_size(1);
        assert!(matches!(
            locals.get_float(0),
            Err(InvalidLocalVariable {
                expected,
                actual
            }) if expected == "float" && actual == "unused"
        ));
    }

    #[test]
    fn test_get_double() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set(0, Value::Double(42.1))?;
        let value = locals.get_double(0)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_get_double_invalid_index() {
        let locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.get_double(0),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_get_double_invalid_type() {
        let locals = LocalVariables::with_max_size(1);
        assert!(matches!(
            locals.get_double(0),
            Err(InvalidLocalVariable {
                expected,
                actual
            }) if expected == "double" && actual == "unused"
        ));
    }

    #[tokio::test]
    async fn test_get_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut locals = LocalVariables::with_max_size(2);
        let reference = Reference::from(vec![42i8]);
        let object = Value::new_object(thread.vm()?.garbage_collector(), reference);
        locals.set_object(0, None)?;
        locals.set(1, object.clone())?;
        assert!(locals.get_object(0)?.is_none());
        assert_eq!(locals.get(1)?, object);
        Ok(())
    }

    #[test]
    fn test_get_object_invalid_index() {
        let locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.get_object(0),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_get_object_invalid_type() {
        let locals = LocalVariables::with_max_size(1);
        assert!(matches!(
            locals.get_object(0),
            Err(InvalidLocalVariable {
                expected,
                actual
            }) if expected == "object" && actual == "unused"
        ));
    }

    #[test]
    fn test_set() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set(0, Value::Int(42))?;
        assert_eq!(locals.get_int(0)?, 42);
        Ok(())
    }

    #[test]
    fn test_set_invalid_index() {
        let mut locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.set(0, Value::Object(None)),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_set_int() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_int(0, 42)?;
        assert_eq!(locals.get_int(0)?, 42);
        Ok(())
    }

    #[test]
    fn test_set_int_invalid_index() {
        let mut locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.set_int(0, 42),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_set_long() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_long(0, 42)?;
        assert_eq!(locals.get_long(0)?, 42);
        Ok(())
    }

    #[test]
    fn test_set_long_invalid_index() {
        let mut locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.set_long(0, 42),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_set_float() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_float(0, 42.1)?;
        let value = locals.get_float(0)? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_set_float_invalid_index() {
        let mut locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.set_float(0, 42.1),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_set_double() -> Result<()> {
        let mut locals = LocalVariables::with_max_size(1);
        locals.set_double(0, 42.1)?;
        let value = locals.get_double(0)? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_set_double_invalid_index() {
        let mut locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.set_double(0, 42.1),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[tokio::test]
    async fn test_set_object() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let mut locals = LocalVariables::with_max_size(2);
        let reference = Reference::from(vec![42i8]);
        let object_value = Value::new_object(thread.vm()?.garbage_collector(), reference);
        let Value::Object(wrapped_object) = object_value else {
            panic!("expected object")
        };

        locals.set_object(0, None)?;
        locals.set_object(1, wrapped_object)?;
        assert!(locals.get_object(0)?.is_none());
        let retrieved = locals.get_object(1)?;
        assert!(retrieved.is_some());
        assert_eq!(
            retrieved
                .expect("retrieved object")
                .as_reference()?
                .as_byte_vec_ref()?,
            &[42i8]
        );
        Ok(())
    }

    #[test]
    fn test_set_object_invalid_index() {
        let mut locals = LocalVariables::with_max_size(0);
        assert!(matches!(
            locals.set_object(0, None),
            Err(InvalidLocalVariableIndex(0))
        ));
    }

    #[test]
    fn test_len() -> Result<()> {
        let mut local_variables = LocalVariables::with_max_size(3);
        assert_eq!(local_variables.len(), 0);
        local_variables.set(1, Value::Int(42))?;
        assert_eq!(local_variables.len(), 2);
        Ok(())
    }

    #[test]
    fn test_is_empty() -> Result<()> {
        let mut local_variables = LocalVariables::with_max_size(3);
        assert!(local_variables.is_empty());
        local_variables.set(1, Value::Int(42))?;
        assert!(!local_variables.is_empty());
        Ok(())
    }

    #[test]
    fn test_display() -> Result<()> {
        let mut local_variables = LocalVariables::with_max_size(6);
        local_variables.set(0, Value::Int(1))?;
        local_variables.set(1, Value::Long(42))?;
        local_variables.set(2, Value::Float(2.3))?;
        local_variables.set(4, Value::Double(42.1))?;
        assert_eq!(
            "[int(1), long(42), float(2.3), unused, double(42.1), unused]",
            local_variables.to_string()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_frame_value_pin_reset_and_heap_ref_paths() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let ref_val = Value::new_object(gc, Reference::from(vec![9i8]));
        let Value::Object(Some(gc_obj)) = ref_val.clone() else {
            panic!("expected gc object");
        };
        let href = gc_obj.heap_ref();

        assert!(matches!(
            FrameValue::from_value(&Value::Unused),
            FrameValue::Unused
        ));
        assert_eq!(
            FrameValue::Object(href).into_value(None, None),
            Value::Object(None)
        );
        assert!(
            FrameValue::Object(href)
                .format_for_error(None, Some(&gc_obj))
                .starts_with("Object(")
        );
        assert_eq!(
            FrameValue::Object(href).format_for_error(None, None),
            "Object(<managed>)"
        );

        // LocalVariables::new with a live object sets gc
        let from_new = LocalVariables::new(vec![ref_val.clone(), Value::Long(7)]);
        assert_eq!(from_new.get_heap_ref(0)?, href);
        assert!(from_new.get_heap_ref(1).is_err());
        assert!(matches!(
            from_new.get_heap_ref(99),
            Err(InvalidLocalVariableIndex(99))
        ));
        assert!(matches!(from_new.get_frame_value(1)?, FrameValue::Long(7)));
        assert!(matches!(
            from_new.get_frame_value(99),
            Err(InvalidLocalVariableIndex(99))
        ));

        // reset() while pinned (with object) and while unpinned (with wide value + padding)
        let mut locals = LocalVariables::with_max_size(4);
        locals.reset([ref_val.clone(), Value::Int(3)], 4);
        assert_eq!(locals.get_heap_ref(0)?, href);
        let _ = locals.unpin_for_sync(gc);
        let param_slots = locals.reset([Value::Long(12), Value::Int(5)], 6);
        assert_eq!(param_slots, 3);
        assert_eq!(locals.len(), 3);
        locals.pin(gc);
        assert_eq!(locals.get_long(0)?, 12);

        // overwrite_from_frame_slice: pinned with gc = Some and pinned with gc = None
        locals.overwrite_from_frame_slice(&[
            FrameValue::Object(href),
            FrameValue::Int(4),
            FrameValue::Object(HeapRef::NULL),
        ]);
        assert_eq!(locals.get_heap_ref(0)?, href);

        let mut no_gc_locals = LocalVariables::with_max_size(2);
        no_gc_locals.overwrite_from_frame_slice(&[FrameValue::Int(1), FrameValue::Unused]);
        assert_eq!(no_gc_locals.get_int(0)?, 1);

        // set_frame_value OOB and pinned sync_pinned_slot
        assert!(matches!(
            locals.set_frame_value(999, FrameValue::Int(1)),
            Err(InvalidLocalVariableIndex(999))
        ));
        locals.set_frame_value(0, FrameValue::Object(href))?;
        locals.set_frame_value(1, FrameValue::Int(77))?;
        assert_eq!(locals.get_int(1)?, 77);

        // set() covering Object, Long, Unused in pinned mode
        let mut pinned_set = LocalVariables::with_max_size(4);
        pinned_set.set(0, ref_val)?;
        pinned_set.set(1, Value::Long(88))?;
        pinned_set.set(3, Value::Unused)?;
        assert_eq!(pinned_set.get_long(1)?, 88);
        Ok(())
    }
}
