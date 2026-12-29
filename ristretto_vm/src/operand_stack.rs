use crate::Error::{InvalidOperand, OperandStackOverflow, OperandStackUnderflow};
use crate::Result;
use crate::local_variables::FrameValue;
use ristretto_classloader::{BorrowedObject, BorrowedValue, GcObject, Value};
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use std::fmt::Display;
use std::sync::Arc;

/// An unexpected value must be formatted and dropped only on the error path.
#[cold]
#[inline(never)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Move the rejected operand's drop into the cold error path"
)]
fn invalid_type(
    expected: &str,
    value: FrameValue,
    gc: Option<&Arc<GarbageCollector>>,
    pinned: Option<GcObject>,
) -> crate::Error {
    InvalidOperand {
        expected: expected.to_owned(),
        actual: value.format_for_error(gc, pinned.as_ref()),
    }
}

/// Operand stack for the Ristretto VM
///
/// # References
/// - [JVMS §2.6.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-2.html#jvms-2.6.2)
#[derive(Debug)]
pub struct OperandStack {
    slots: Vec<FrameValue>,
    sp: usize,
    max_size: usize,
    gc: Option<Arc<GarbageCollector>>,
    /// Present (`Some`) in standalone tests & leased `ActiveFrame`s (1-to-1 parallel with `slots[..sp]`).
    /// Absent (`None`) while inside `JavaStack` on a thread with an active `FrameRootScanner`.
    pinned: Option<Vec<Option<GcObject>>>,
}

impl OperandStack {
    /// Create a new operand stack with a maximum size.
    pub fn with_max_size(max_size: usize) -> Self {
        Self {
            slots: vec![FrameValue::Unused; max_size],
            sp: 0,
            max_size,
            gc: None,
            pinned: Some(Vec::with_capacity(max_size)),
        }
    }

    #[inline]
    pub(crate) fn sp(&self) -> usize {
        self.sp
    }

    #[inline]
    pub(crate) fn set_sp(&mut self, sp: usize) {
        debug_assert!(self.pinned.is_none());
        debug_assert!(sp <= self.slots.len());
        self.sp = sp;
    }

    #[inline]
    pub(crate) fn raw_slots_mut(&mut self) -> &mut [FrameValue] {
        debug_assert!(self.pinned.is_none());
        &mut self.slots
    }

    #[inline]
    pub(crate) fn raw_live_slice(&self) -> &[FrameValue] {
        self.slots.get(..self.sp).unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn reset_unpinned(&mut self, max_size: usize) {
        debug_assert!(self.pinned.is_none());
        self.sp = 0;
        self.max_size = max_size;
        if self.slots.capacity() > max_size.saturating_mul(4).max(16) {
            self.slots.clear();
            self.slots.shrink_to(max_size);
        }
        if self.slots.len() < max_size {
            self.slots.resize(max_size, FrameValue::Unused);
        } else {
            self.slots.truncate(max_size);
        }
    }

    #[inline]
    pub(crate) fn collector(&self) -> Option<&Arc<GarbageCollector>> {
        self.gc.as_ref()
    }

    #[inline]
    pub(crate) fn is_unpinned_sync(&self) -> bool {
        self.pinned.is_none()
    }

    /// Bind to `gc` and switch into zero-refcount sync mode (roots scanned by `FrameRootScanner`).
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
            let live = self.slots.get(..self.sp).unwrap_or(&[]);
            let mut pinned = Vec::with_capacity(live.len());
            for &slot in live {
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

    /// Visit every non-null managed reference held on this operand stack (`FrameRootScanner`).
    #[inline]
    pub(crate) fn visit_roots(&self, visitor: &mut dyn FnMut(*mut ObjectHeader)) {
        for &slot in self.slots.get(..self.sp).unwrap_or(&[]) {
            if let FrameValue::Object(href) = slot
                && !href.is_null()
            {
                visitor(href.0);
            }
        }
    }

    #[inline]
    pub(crate) fn reset(&mut self, max_size: usize) {
        self.sp = 0;
        self.max_size = max_size;
        if self.slots.capacity() > max_size.saturating_mul(4).max(16) {
            self.slots.clear();
            self.slots.shrink_to(max_size);
        }
        if self.slots.len() < max_size {
            self.slots.resize(max_size, FrameValue::Unused);
        } else {
            self.slots.truncate(max_size);
        }
        if let Some(pinned) = &mut self.pinned {
            pinned.clear();
            if pinned.capacity() > max_size.saturating_mul(4).max(16) {
                pinned.shrink_to(max_size);
            }
            pinned.reserve(max_size);
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.slots.capacity()
    }

    /// Borrow the raw `FrameValue` stack slice for zero-copy Register-VM entry.
    #[inline]
    pub(crate) fn as_frame_slice(&self) -> &[FrameValue] {
        self.slots.get(..self.sp).unwrap_or(&[])
    }

    /// Overwrite the operand stack directly from Register-VM sync-point values.
    #[inline]
    pub(crate) fn overwrite_from_frame_slice(&mut self, values: &[FrameValue]) {
        if self.slots.len() < values.len() {
            self.slots.resize(values.len(), FrameValue::Unused);
        }
        if let Some(dst) = self.slots.get_mut(..values.len()) {
            dst.copy_from_slice(values);
        }
        self.sp = values.len();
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

    /// Materialize the last `count` operands as rooted `Value`s (cold slow-path calls/monitors/JIT).
    pub(crate) fn last_values(&self, count: usize) -> Result<Vec<Value>> {
        let Some(start) = self.sp.checked_sub(count) else {
            return Err(OperandStackUnderflow);
        };
        let Some(slice) = self.slots.get(start..self.sp) else {
            return Err(OperandStackUnderflow);
        };
        let mut values = Vec::with_capacity(slice.len());
        for (offset, &fv) in slice.iter().enumerate() {
            values.push(fv.into_value(self.gc.as_ref(), self.pinned_ref(start + offset).cloned()));
        }
        Ok(values)
    }

    /// Pop and copy the last `count` raw `FrameValue`s (zero refcounting!).
    #[inline]
    pub(crate) fn drain_frame_values(
        &mut self,
        count: usize,
    ) -> Result<std::vec::IntoIter<FrameValue>> {
        debug_assert!(self.pinned.is_none());
        let Some(start) = self.sp.checked_sub(count) else {
            return Err(OperandStackUnderflow);
        };
        let Some(slice) = self.slots.get(start..self.sp) else {
            return Err(OperandStackUnderflow);
        };
        let drained = slice.to_vec();
        self.sp = start;
        Ok(drained.into_iter())
    }

    /// Move call arguments into rooted `Value`s.
    pub(crate) fn drain_values(&mut self, count: usize) -> Result<std::vec::IntoIter<Value>> {
        let Some(start) = self.sp.checked_sub(count) else {
            return Err(OperandStackUnderflow);
        };
        let Some(slice) = self.slots.get(start..self.sp) else {
            return Err(OperandStackUnderflow);
        };
        let mut values = Vec::with_capacity(count);
        if let Some(pinned) = &mut self.pinned {
            for (&fv, pin) in slice.iter().zip(pinned.drain(start..)) {
                values.push(fv.into_value(self.gc.as_ref(), pin));
            }
        } else {
            for &fv in slice {
                values.push(fv.into_value(self.gc.as_ref(), None));
            }
        }
        self.sp = start;
        Ok(values.into_iter())
    }

    /// Drain the last `n` values from the operand stack.
    ///
    /// If `n` is greater than the stack length, drains all values.
    pub fn drain_last(&mut self, n: usize) -> Vec<Value> {
        let split_idx = self.sp.saturating_sub(n);
        let slice = self.slots.get(split_idx..self.sp).unwrap_or(&[]);
        let mut values = Vec::with_capacity(slice.len());
        if let Some(pinned) = &mut self.pinned {
            for (&fv, pin) in slice.iter().zip(pinned.drain(split_idx..)) {
                values.push(fv.into_value(self.gc.as_ref(), pin));
            }
        } else {
            for &fv in slice {
                values.push(fv.into_value(self.gc.as_ref(), None));
            }
        }
        self.sp = split_idx;
        values
    }

    /// Zero-refcount peek at an operand by its depth from the top (0 = top).
    #[inline]
    pub(crate) fn peek_frame_at(&self, depth: usize) -> Result<FrameValue> {
        let Some(value) = self
            .sp
            .checked_sub(depth + 1)
            .and_then(|index| self.slots.get(index).copied())
        else {
            return Err(OperandStackUnderflow);
        };
        Ok(value)
    }

    /// Invokes `f` with a zero-allocation borrowed view of the top `count` stack operands.
    ///
    /// Every non-null reference currently on the stack remains rooted by `self.pinned` or the
    /// thread's `FrameRootScanner` for the duration of the immutable borrow `&self`.
    #[inline]
    pub(crate) fn with_borrowed_last<R>(
        &self,
        count: usize,
        gc: &Arc<GarbageCollector>,
        f: impl FnOnce(&[BorrowedValue<'_>]) -> R,
    ) -> Result<R> {
        let start = self.sp.checked_sub(count).ok_or(OperandStackUnderflow)?;
        let slice = self
            .slots
            .get(start..self.sp)
            .ok_or(OperandStackUnderflow)?;
        let convert = |fv: FrameValue| match fv {
            FrameValue::Int(v) => BorrowedValue::Int(v),
            FrameValue::Long(v) => BorrowedValue::Long(v),
            FrameValue::Float(v) => BorrowedValue::Float(v),
            FrameValue::Double(v) => BorrowedValue::Double(v),
            FrameValue::Object(href) => {
                #[expect(
                    unsafe_code,
                    reason = "all live stack references remain rooted for the lifetime of `&self`"
                )]
                // SAFETY: `href` is a live rooted reference stored in this frame's operand stack
                // and remains rooted for the duration of `&self`.
                let obj = unsafe { BorrowedObject::from_heap_ref(gc, href) };
                BorrowedValue::Object(obj)
            }
            FrameValue::Unused => BorrowedValue::Int(0),
        };
        if slice.len() <= 8 {
            let mut buf = [BorrowedValue::Int(0); 8];
            for (slot, &fv) in buf.iter_mut().zip(slice.iter()) {
                *slot = convert(fv);
            }
            let borrowed = buf.get(..slice.len()).unwrap_or(&[]);
            Ok(f(borrowed))
        } else {
            let args: Vec<BorrowedValue<'_>> = slice.iter().copied().map(convert).collect();
            Ok(f(&args))
        }
    }

    /// Discard the top `count` entries after validated peek-based sync fast paths.
    #[inline]
    pub(crate) fn discard(&mut self, count: usize) {
        let new_len = self.sp.saturating_sub(count);
        self.sp = new_len;
        if let Some(pinned) = &mut self.pinned {
            pinned.truncate(new_len);
        }
    }

    /// Clear the operand stack.
    pub fn clear(&mut self) {
        self.sp = 0;
        if let Some(pinned) = &mut self.pinned {
            pinned.clear();
        }
    }

    /// Zero-refcount push of a raw `FrameValue` onto the operand stack.
    #[expect(
        clippy::inline_always,
        reason = "Hot stack/local opcodes eliminate generic value handling when this is inlined"
    )]
    #[inline(always)]
    pub(crate) fn push_frame_value(&mut self, value: FrameValue) -> Result<()> {
        let Some(slot) = self.slots.get_mut(self.sp) else {
            return Err(OperandStackOverflow);
        };
        *slot = value;
        self.sp += 1;
        if self.pinned.is_some() {
            self.push_pinned_for_frame_value(value);
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn push_pinned_for_frame_value(&mut self, value: FrameValue) {
        let obj = match value {
            FrameValue::Object(href) if !href.is_null() => self
                .gc
                .as_ref()
                .and_then(|gc| GcObject::from_heap_ref_rooted(gc, href)),
            _ => None,
        };
        if let Some(pinned) = &mut self.pinned {
            pinned.push(obj);
        }
    }

    /// Zero-refcount pop of a raw `FrameValue` from the operand stack.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "Hot stack/local opcodes eliminate generic value handling when this is inlined"
    )]
    pub(crate) fn pop_frame_value(&mut self) -> Result<FrameValue> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        if let Some(pinned) = &mut self.pinned {
            let _ = pinned.pop();
        }
        Ok(value)
    }

    /// Zero-refcount push of a `HeapRef` onto the operand stack.
    #[inline]
    pub(crate) fn push_heap_ref(&mut self, href: HeapRef) -> Result<()> {
        self.push_frame_value(FrameValue::Object(href))
    }

    /// Zero-refcount pop of a `HeapRef` from the operand stack.
    #[inline]
    pub(crate) fn pop_heap_ref(&mut self) -> Result<HeapRef> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        match value {
            FrameValue::Object(href) => Ok(href),
            value => Err(invalid_type("object", value, self.gc.as_ref(), pin)),
        }
    }

    /// Push a value onto the operand stack.
    #[expect(
        clippy::inline_always,
        reason = "Primitive opcode handlers eliminate generic value handling when this is inlined"
    )]
    #[inline(always)]
    pub fn push(&mut self, value: Value) -> Result<()> {
        let Some(slot) = self.slots.get_mut(self.sp) else {
            return Err(OperandStackOverflow);
        };
        let fv = FrameValue::from_value(&value);
        *slot = fv;
        self.sp += 1;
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
            pinned.push(obj);
        }
        Ok(())
    }

    /// Push an int value onto the operand stack.
    #[inline]
    pub fn push_int(&mut self, value: i32) -> Result<()> {
        self.push_frame_value(FrameValue::Int(value))
    }

    /// Push a long value onto the operand stack.
    #[inline]
    pub fn push_long(&mut self, value: i64) -> Result<()> {
        self.push_frame_value(FrameValue::Long(value))
    }

    /// Push a float value onto the operand stack.
    #[inline]
    pub fn push_float(&mut self, value: f32) -> Result<()> {
        self.push_frame_value(FrameValue::Float(value))
    }

    /// Push a double value onto the operand stack.
    #[inline]
    pub fn push_double(&mut self, value: f64) -> Result<()> {
        self.push_frame_value(FrameValue::Double(value))
    }

    /// Push a reference onto the operand stack.
    #[inline]
    pub fn push_object(&mut self, value: Option<GcObject>) -> Result<()> {
        self.push(Value::Object(value))
    }

    /// Pop a value from the operand stack.
    #[inline]
    pub fn pop(&mut self) -> Result<Value> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        Ok(value.into_value(self.gc.as_ref(), pin))
    }

    /// Pop an int from the operand stack.
    #[inline]
    pub fn pop_int(&mut self) -> Result<i32> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        match value {
            FrameValue::Int(value) => Ok(value),
            value => Err(invalid_type("int", value, self.gc.as_ref(), pin)),
        }
    }

    /// Pop a long from the operand stack.
    #[inline]
    pub fn pop_long(&mut self) -> Result<i64> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        match value {
            FrameValue::Long(value) => Ok(value),
            value => Err(invalid_type("long", value, self.gc.as_ref(), pin)),
        }
    }

    /// Pop a float from the operand stack.
    #[inline]
    pub fn pop_float(&mut self) -> Result<f32> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        match value {
            FrameValue::Float(value) => Ok(value),
            value => Err(invalid_type("float", value, self.gc.as_ref(), pin)),
        }
    }

    /// Pop a double from the operand stack.
    #[inline]
    pub fn pop_double(&mut self) -> Result<f64> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        match value {
            FrameValue::Double(value) => Ok(value),
            value => Err(invalid_type("double", value, self.gc.as_ref(), pin)),
        }
    }

    /// Pop a null or object from the operand stack.
    #[inline]
    pub fn pop_object(&mut self) -> Result<Option<GcObject>> {
        let Some(new_sp) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(new_sp) else {
            return Err(OperandStackUnderflow);
        };
        self.sp = new_sp;
        let pin = self.pinned.as_mut().and_then(Vec::pop).flatten();
        match value {
            FrameValue::Object(href) => {
                if href.is_null() {
                    Ok(None)
                } else if let Some(obj) = pin {
                    Ok(Some(obj))
                } else {
                    Ok(self
                        .gc
                        .as_ref()
                        .and_then(|gc| GcObject::from_heap_ref_rooted(gc, href)))
                }
            }
            value => Err(invalid_type("object", value, self.gc.as_ref(), pin)),
        }
    }

    /// Peek at the top value on the operand stack.
    #[inline]
    pub fn peek(&self) -> Result<Value> {
        let Some(top) = self.sp.checked_sub(1) else {
            return Err(OperandStackUnderflow);
        };
        let Some(&value) = self.slots.get(top) else {
            return Err(OperandStackUnderflow);
        };
        Ok(value.into_value(self.gc.as_ref(), self.pinned_ref(top).cloned()))
    }

    /// Get the number of values on the operand stack.
    pub fn len(&self) -> usize {
        self.sp
    }

    /// Check if the operand stack is empty.
    pub fn is_empty(&self) -> bool {
        self.sp == 0
    }
}

impl Display for OperandStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut values = Vec::new();
        for (index, &stack_entry) in self.slots.get(..self.sp).unwrap_or(&[]).iter().enumerate() {
            let value = stack_entry.format_for_error(self.gc.as_ref(), self.pinned_ref(index));
            let chars: Vec<char> = value.chars().collect();
            if chars.len() > 100 {
                let mut value = chars.iter().take(97).collect::<String>();
                value.push_str("...");
                values.push(value);
            } else {
                values.push(value);
            }
        }
        write!(f, "[{}]", values.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operand_stack::OperandStack;
    use ristretto_classloader::Reference;
    use ristretto_gc::GarbageCollector;

    #[test]
    fn reused_capacity_preserves_declared_limit_and_arguments() -> Result<()> {
        let mut stack = OperandStack::with_max_size(16);
        stack.push_long(42)?;
        let allocation = stack.slots.as_ptr();
        stack.reset(2);
        assert!(stack.is_empty());
        stack.push_int(7)?;
        stack.push_double(2.0)?;
        assert!(matches!(stack.push_int(8), Err(OperandStackOverflow)));
        assert!(matches!(stack.last_values(3), Err(OperandStackUnderflow)));
        assert!(matches!(stack.drain_values(3), Err(OperandStackUnderflow)));
        assert_eq!(2, stack.len());
        assert_eq!(stack.last_values(1)?, &[Value::Double(2.0)]);
        assert_eq!(stack.drain_values(1)?.next(), Some(Value::Double(2.0)));
        assert_eq!(stack.pop_int()?, 7);
        assert_eq!(allocation, stack.slots.as_ptr());
        stack.reset(0);
        assert!(matches!(stack.push_int(1), Err(OperandStackOverflow)));
        Ok(())
    }

    #[test]
    fn reuse_does_not_carry_large_buffers_into_small_frames() -> Result<()> {
        let mut stack = OperandStack::with_max_size(16_384);
        stack.reset(1);
        assert!(stack.capacity() <= 16);
        stack.push_int(42)?;
        let mut locals = crate::LocalVariables::with_max_size(16_384);
        locals.reset([Value::Int(7)], 1);
        assert!(locals.capacity() <= 16);
        assert_eq!(7, locals.get_int(0)?);
        assert!(locals.get(1).is_err());
        Ok(())
    }

    #[test]
    fn test_drain_last() -> Result<()> {
        let mut stack = OperandStack::with_max_size(4);
        stack.push_int(1)?;
        stack.push_int(2)?;
        stack.push_int(3)?;
        stack.push_int(4)?;
        let values = stack.drain_last(2);
        assert_eq!(values.as_slice(), &[Value::Int(3), Value::Int(4)]);
        Ok(())
    }

    #[test]
    fn test_can_push_and_pop_values() -> Result<()> {
        let mut stack = OperandStack::with_max_size(2);
        stack.push_int(1)?;
        stack.push_int(2)?;

        assert_eq!(stack.len(), 2);

        assert_eq!(stack.pop()?, Value::Int(2));
        assert_eq!(stack.pop()?, Value::Int(1));
        Ok(())
    }

    #[test]
    fn test_pop_int() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        stack.push_int(42)?;
        assert_eq!(stack.pop_int()?, 42);
        Ok(())
    }

    #[test]
    fn test_pop_int_invalid_operand() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        stack.push_object(None)?;
        assert!(matches!(
            stack.pop_int(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "int" && actual == "Object(null)"
        ));
        Ok(())
    }

    #[test]
    fn test_pop_long() -> Result<()> {
        let mut stack = OperandStack::with_max_size(2);
        stack.push_long(42)?;
        assert_eq!(stack.pop_long()?, 42);
        Ok(())
    }

    #[test]
    fn test_pop_long_invalid_operand() -> Result<()> {
        let mut stack = OperandStack::with_max_size(2);
        stack.push_double(42.1)?;
        assert!(matches!(
            stack.pop_long(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "long" && actual == "double(42.1)"
        ));
        Ok(())
    }

    #[test]
    fn test_pop_float() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        stack.push_float(42.1)?;
        let value = stack.pop_float()? - 42.1f32;
        assert!(value.abs() < 0.1f32);
        Ok(())
    }

    #[test]
    fn test_pop_float_invalid_operand() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        stack.push_object(None)?;
        assert!(matches!(
            stack.pop_float(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "float" && actual == "Object(null)"
        ));
        Ok(())
    }

    #[test]
    fn test_pop_double() -> Result<()> {
        let mut stack = OperandStack::with_max_size(2);
        stack.push_double(42.1)?;
        let value = stack.pop_double()? - 42.1f64;
        assert!(value.abs() < 0.1f64);
        Ok(())
    }

    #[test]
    fn test_pop_double_invalid_operand() -> Result<()> {
        let mut stack = OperandStack::with_max_size(2);
        stack.push_long(42)?;
        assert!(matches!(
            stack.pop_double(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "double" && actual == "long(42)"
        ));
        Ok(())
    }

    #[test]
    fn test_pop_object() -> Result<()> {
        let collector = GarbageCollector::new();
        let mut stack = OperandStack::with_max_size(2);
        let object = Reference::from(vec![42i8]);
        stack.push_object(None)?;
        let Value::Object(Some(wrapped_object)) = Value::new_object(&collector, object) else {
            panic!("expected object");
        };
        stack.push_object(Some(wrapped_object))?;
        let popped = stack.pop_object()?;
        assert!(popped.is_some());
        assert_eq!(
            popped
                .expect("popped object")
                .as_reference()?
                .as_byte_vec_ref()?,
            &[42i8]
        );
        assert!(stack.pop_object()?.is_none());
        Ok(())
    }

    #[test]
    fn test_pop_object_invalid_operand() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        stack.push_int(42)?;
        assert!(matches!(
            stack.pop_object(),
            Err(InvalidOperand {
                expected,
                actual
            }) if expected == "object" && actual == "int(42)"
        ));
        Ok(())
    }

    #[test]
    fn test_pop_underflow() {
        let mut stack = OperandStack::with_max_size(1);
        let result = stack.pop();
        assert!(matches!(result, Err(OperandStackUnderflow)));
    }

    #[test]
    fn test_push_overflow() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        stack.push_int(42)?;
        let result = stack.push_int(43);
        assert!(matches!(result, Err(OperandStackOverflow)));
        Ok(())
    }

    #[test]
    fn test_peek_top_value() -> Result<()> {
        let mut stack = OperandStack::with_max_size(2);
        stack.push_int(1)?;
        stack.push_int(2)?;

        assert_eq!(stack.peek()?, Value::Int(2));
        assert_eq!(stack.len(), 2);
        Ok(())
    }

    #[test]
    fn test_peek_underflow() {
        let stack = OperandStack::with_max_size(1);
        let result = stack.peek();
        assert!(matches!(result, Err(OperandStackUnderflow)));
    }

    #[test]
    fn test_is_empty() -> Result<()> {
        let mut stack = OperandStack::with_max_size(1);
        assert!(stack.is_empty());

        stack.push_int(42)?;
        assert!(!stack.is_empty());
        Ok(())
    }

    #[test]
    fn test_display() -> Result<()> {
        let mut stack = OperandStack::with_max_size(4);
        stack.push_int(1)?;
        stack.push_int(2)?;
        assert_eq!("[int(1), int(2)]", stack.to_string());
        Ok(())
    }

    #[test]
    fn test_unpinned_reset_shrink_and_typed_underflows() {
        let mut stack = OperandStack::with_max_size(1);
        assert!(matches!(stack.pop_int(), Err(OperandStackUnderflow)));
        assert!(matches!(stack.pop_long(), Err(OperandStackUnderflow)));
        assert!(matches!(stack.pop_float(), Err(OperandStackUnderflow)));
        assert!(matches!(stack.pop_double(), Err(OperandStackUnderflow)));
        assert!(matches!(stack.pop_object(), Err(OperandStackUnderflow)));

        stack.reset(64);
        stack.reset(1);
        assert_eq!(stack.sp(), 0);

        let gc = Arc::new(GarbageCollector::new());
        let _ = stack.unpin_for_sync(&gc);
        stack.reset_unpinned(64);
        if let Some(first) = stack.raw_slots_mut().first_mut() {
            *first = FrameValue::Int(99);
        }
        stack.set_sp(1);
        assert_eq!(stack.raw_live_slice().len(), 1);
        stack.reset_unpinned(1);
        assert_eq!(stack.sp(), 0);
        assert!(stack.is_empty());
    }

    #[tokio::test]
    async fn test_pinned_unpinned_slice_borrowed_and_heap_ref_paths() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let ref_val = Value::new_object(gc, Reference::from(vec![7i8, 8i8]));
        let Value::Object(Some(gc_obj)) = ref_val else {
            panic!("expected gc object");
        };
        let href = gc_obj.heap_ref();

        // pin() when gc is None and with a live object
        let mut stack = OperandStack::with_max_size(4);
        stack.push_frame_value(FrameValue::Object(href))?;
        stack.pin(gc);
        assert_eq!(stack.len(), 1);
        let popped = stack.pop_object()?;
        assert!(popped.is_some());

        // overwrite_from_frame_slice: resize beyond initial capacity, pinned with gc = Some
        let mut pinned_with_gc = OperandStack::with_max_size(1);
        pinned_with_gc.pin(gc);
        pinned_with_gc.overwrite_from_frame_slice(&[
            FrameValue::Object(href),
            FrameValue::Int(11),
            FrameValue::Object(HeapRef::NULL),
        ]);
        assert_eq!(pinned_with_gc.len(), 3);

        // overwrite_from_frame_slice: pinned with gc = None
        let mut pinned_no_gc = OperandStack::with_max_size(1);
        pinned_no_gc.overwrite_from_frame_slice(&[FrameValue::Int(5), FrameValue::Long(9)]);
        assert_eq!(pinned_no_gc.len(), 2);

        // push_frame_value while pinned with non-null object & pop_heap_ref paths
        pinned_with_gc.clear();
        pinned_with_gc.push_frame_value(FrameValue::Object(href))?;
        assert_eq!(pinned_with_gc.pop_heap_ref()?, href);
        pinned_with_gc.push_int(3)?;
        assert!(pinned_with_gc.pop_heap_ref().is_err());
        assert!(matches!(
            pinned_with_gc.pop_heap_ref(),
            Err(OperandStackUnderflow)
        ));

        // underflows on last_values, drain_frame_values, drain_values, peek_frame_at, pop_frame_value
        let mut empty = OperandStack::with_max_size(2);
        assert!(matches!(empty.last_values(1), Err(OperandStackUnderflow)));
        assert!(matches!(empty.drain_values(1), Err(OperandStackUnderflow)));
        assert!(matches!(empty.peek_frame_at(0), Err(OperandStackUnderflow)));
        assert!(matches!(
            empty.pop_frame_value(),
            Err(OperandStackUnderflow)
        ));
        let _ = empty.unpin_for_sync(gc);
        assert!(matches!(
            empty.drain_frame_values(1),
            Err(OperandStackUnderflow)
        ));
        empty.push_int(1)?;
        empty.push_object(Some(gc_obj))?;
        let popped_unpinned = empty.pop_object()?;
        assert!(popped_unpinned.is_some());
        empty.push_int(2)?;
        let drained = empty.drain_last(2);
        assert_eq!(drained.len(), 2);

        // with_borrowed_last covering Float, Unused, Object, and > 8 elements (heap Vec path)
        let mut wide = OperandStack::with_max_size(12);
        let _ = wide.unpin_for_sync(gc);
        wide.overwrite_from_frame_slice(&[
            FrameValue::Int(1),
            FrameValue::Long(2),
            FrameValue::Float(3.5),
            FrameValue::Double(4.5),
            FrameValue::Object(href),
            FrameValue::Unused,
            FrameValue::Int(7),
            FrameValue::Int(8),
            FrameValue::Int(9),
            FrameValue::Int(10),
        ]);
        let count_small = wide.with_borrowed_last(6, gc, |vals| vals.len())?;
        assert_eq!(count_small, 6);
        let count_large = wide.with_borrowed_last(10, gc, |vals| vals.len())?;
        assert_eq!(count_large, 10);

        // overflow on push() and typed underflows
        let mut tiny = OperandStack::with_max_size(1);
        tiny.push(Value::Int(1))?;
        assert!(matches!(
            tiny.push(Value::Int(2)),
            Err(OperandStackOverflow)
        ));
        assert_eq!(tiny.pop()?, Value::Int(1));
        assert!(matches!(tiny.pop(), Err(OperandStackUnderflow)));
        Ok(())
    }
}
