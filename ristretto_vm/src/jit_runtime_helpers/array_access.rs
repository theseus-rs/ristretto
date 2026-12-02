//! Array guards never span runtime waits or throwable construction.
use super::{
    ArrayIndexOutOfBoundsException, FlatReference, FlatReferenceMut, GcObject, InternalError,
    NullPointerException, Ordering, Result, RuntimeContext, Value, gc_ref_from_ptr,
    set_top_frame_pc, store_pending_error, store_pending_error_async,
};
use ristretto_jit::{ArrayAccessKind, ArrayAccessRequest};

impl RuntimeContext {
    pub(crate) async fn invoke_array_access(
        &self,
        request: ArrayAccessRequest,
        arguments: &[i64],
    ) -> Result<i64> {
        let bci = i32::try_from(request.bci)?;
        self.current_bci.store(bci, Ordering::Relaxed);
        set_top_frame_pc(self, bci);
        let result =
            Operation::new(self, request.kind, arguments).and_then(|operation| operation.execute());
        match result.and_then(|value| result_bits(self, value)) {
            Ok(bits) => Ok(bits),
            Err(error) => {
                store_pending_error_async(self, error).await;
                Ok(0)
            }
        }
    }
}

/// Synchronous embedding preserves its completion contract. Flat arrays need no lock.
pub(super) fn synchronous(ctx: &RuntimeContext, kind: ArrayAccessKind, arguments: &[i64]) -> i64 {
    let result = Operation::new(ctx, kind, arguments).and_then(|operation| operation.execute());
    match result.and_then(|value| result_bits(ctx, value)) {
        Ok(bits) => bits,
        Err(error) => {
            store_pending_error(ctx, error);
            0
        }
    }
}

fn result_bits(ctx: &RuntimeContext, value: Value) -> Result<i64> {
    Ok(match value {
        Value::Int(value) => i64::from(value),
        Value::Long(value) => value,
        Value::Float(value) => i64::from(value.to_bits()),
        Value::Double(value) => i64::from_ne_bytes(value.to_bits().to_ne_bytes()),
        Value::Object(Some(owner)) => ctx.retain_owned_helper_result(owner)?,
        _ => 0,
    })
}

struct Operation {
    kind: ArrayAccessKind,
    array: GcObject,
    index: i32,
    value: i64,
}

impl Operation {
    fn new(ctx: &RuntimeContext, kind: ArrayAccessKind, arguments: &[i64]) -> Result<Self> {
        if arguments.len() != kind.argument_count() {
            return Err(InternalError(
                "invalid array-access argument count".to_owned(),
            ));
        }
        let array = arguments
            .first()
            .copied()
            .ok_or_else(|| InternalError("missing array".to_owned()))?;
        if array == 0 {
            return Err(NullPointerException(None).into());
        }
        Ok(Self {
            kind,
            array: gc_ref_from_ptr(ctx, array)?,
            index: arguments
                .get(1)
                .copied()
                .map(i32::try_from)
                .transpose()?
                .unwrap_or_default(),
            value: arguments.get(2).copied().unwrap_or_default(),
        })
    }

    fn execute(&self) -> Result<Value> {
        if self.kind.argument_count() == 3 {
            let mut guard = self.array.as_reference_mut()?;
            self.store(&mut guard)
        } else {
            let guard = self.array.as_reference()?;
            self.load(&guard)
        }
    }

    fn load(&self, array: &FlatReference<'_>) -> Result<Value> {
        use ArrayAccessKind as A;
        Ok(match (self.kind, array) {
            (A::Length, array) => {
                let length = match array {
                    FlatReference::BooleanArray(a) | FlatReference::ByteArray(a) => a.len(),
                    FlatReference::CharArray(a) => a.len(),
                    FlatReference::ShortArray(a) => a.len(),
                    FlatReference::IntArray(a) => a.len(),
                    FlatReference::LongArray(a) => a.len(),
                    FlatReference::FloatArray(a) => a.len(),
                    FlatReference::DoubleArray(a) => a.len(),
                    FlatReference::Array(a) => a.len(),
                    FlatReference::Object(_) => return Err(self.wrong_type(array)),
                };
                Value::Int(i32::try_from(length)?)
            }
            (A::ByteLoad, FlatReference::ByteArray(a) | FlatReference::BooleanArray(a)) => {
                Value::Int(i32::from(*element(a, self.index)?))
            }
            (A::CharLoad, FlatReference::CharArray(a)) => {
                Value::Int(i32::from(*element(a, self.index)?))
            }
            (A::ShortLoad, FlatReference::ShortArray(a)) => {
                Value::Int(i32::from(*element(a, self.index)?))
            }
            (A::IntLoad, FlatReference::IntArray(a)) => Value::Int(*element(a, self.index)?),
            (A::LongLoad, FlatReference::LongArray(a)) => Value::Long(*element(a, self.index)?),
            (A::FloatLoad, FlatReference::FloatArray(a)) => Value::Float(*element(a, self.index)?),
            (A::DoubleLoad, FlatReference::DoubleArray(a)) => {
                Value::Double(*element(a, self.index)?)
            }
            (A::ReferenceLoad, FlatReference::Array(a)) => {
                let offset = index(self.index, a.len())?;
                let value = a
                    .get(offset)
                    .ok_or_else(|| InternalError("validated array index missing".to_owned()))?;
                if !matches!(value, Value::Object(_)) {
                    return Err(InternalError(
                        "aaload: element is not an object reference".to_owned(),
                    ));
                }
                value
            }
            _ => return Err(self.wrong_type(array)),
        })
    }

    fn store(&self, array: &mut FlatReferenceMut<'_>) -> Result<Value> {
        use ArrayAccessKind as A;
        match (self.kind, &mut *array) {
            (A::ByteStore, FlatReferenceMut::BooleanArray(a)) => {
                *element_mut(a, self.index)? = (self.value & 1) as i8;
            }
            (A::ByteStore, FlatReferenceMut::ByteArray(a)) => {
                *element_mut(a, self.index)? = self.value as i8;
            }
            (A::CharStore, FlatReferenceMut::CharArray(a)) => {
                *element_mut(a, self.index)? = self.value as u16;
            }
            (A::ShortStore, FlatReferenceMut::ShortArray(a)) => {
                *element_mut(a, self.index)? = self.value as i16;
            }
            (A::IntStore, FlatReferenceMut::IntArray(a)) => {
                *element_mut(a, self.index)? = self.value as i32;
            }
            (A::LongStore, FlatReferenceMut::LongArray(a)) => {
                *element_mut(a, self.index)? = self.value;
            }
            (A::FloatStore, FlatReferenceMut::FloatArray(a)) => {
                *element_mut(a, self.index)? = f32::from_bits(self.value as u32);
            }
            (A::DoubleStore, FlatReferenceMut::DoubleArray(a)) => {
                *element_mut(a, self.index)? = f64::from_bits(self.value as u64);
            }
            _ => return Err(self.wrong_type_mut(array)),
        }
        Ok(Value::Int(0))
    }

    fn wrong_type(&self, array: &FlatReference<'_>) -> crate::Error {
        InternalError(format!(
            "{:?}: invalid array variant {:?}",
            self.kind,
            std::mem::discriminant(array)
        ))
    }

    fn wrong_type_mut(&self, array: &FlatReferenceMut<'_>) -> crate::Error {
        InternalError(format!(
            "{:?}: invalid array variant {:?}",
            self.kind,
            std::mem::discriminant(array)
        ))
    }
}

fn index(index: i32, length: usize) -> Result<usize> {
    usize::try_from(index)
        .ok()
        .filter(|index| *index < length)
        .ok_or_else(|| ArrayIndexOutOfBoundsException { index, length }.into())
}
fn element<T>(values: &[T], offset: i32) -> Result<&T> {
    let offset = index(offset, values.len())?;
    values
        .get(offset)
        .ok_or_else(|| InternalError("validated array index missing".to_owned()))
}
fn element_mut<T>(values: &mut [T], offset: i32) -> Result<&mut T> {
    let offset = index(offset, values.len())?;
    values
        .get_mut(offset)
        .ok_or_else(|| InternalError("validated array index missing".to_owned()))
}
