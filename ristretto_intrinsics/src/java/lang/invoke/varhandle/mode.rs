use crate::bounds;
use ristretto_classloader::Value;
use ristretto_types::Error::InternalError;
use ristretto_types::{Result, Thread};
use std::sync::atomic::Ordering;

/// Access mode categories for `VarHandle` operations.
#[derive(Debug, Clone, Copy)]
#[repr(i32)]
pub(super) enum AccessMode {
    Get = 0,
    Set = 1,
    GetVolatile = 2,
    SetVolatile = 3,
    GetAcquire = 4,
    SetRelease = 5,
    GetOpaque = 6,
    SetOpaque = 7,
    CompareAndSet = 8,
    CompareAndExchange = 9,
    CompareAndExchangeAcquire = 10,
    CompareAndExchangeRelease = 11,
    WeakCompareAndSetPlain = 12,
    WeakCompareAndSet = 13,
    WeakCompareAndSetAcquire = 14,
    WeakCompareAndSetRelease = 15,
    GetAndSet = 16,
    GetAndSetAcquire = 17,
    GetAndSetRelease = 18,
    GetAndAdd = 19,
    GetAndAddAcquire = 20,
    GetAndAddRelease = 21,
    GetAndBitwiseOr = 22,
    GetAndBitwiseOrRelease = 23,
    GetAndBitwiseOrAcquire = 24,
    GetAndBitwiseAnd = 25,
    GetAndBitwiseAndRelease = 26,
    GetAndBitwiseAndAcquire = 27,
    GetAndBitwiseXor = 28,
    GetAndBitwiseXorRelease = 29,
    GetAndBitwiseXorAcquire = 30,
}

/// Element types supported by `VarHandleByteArrayAs*$ArrayHandle` views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ByteArrayViewKind {
    Short,
    Char,
    Int,
    Long,
    Float,
    Double,
}

impl ByteArrayViewKind {
    pub(super) const fn byte_size(self) -> usize {
        match self {
            Self::Short | Self::Char => 2,
            Self::Int | Self::Float => 4,
            Self::Long | Self::Double => 8,
        }
    }
}

/// The storage type of a `VarHandle`, determined structurally from its fields.
#[derive(Debug)]
pub(super) enum VarHandleStorage {
    FieldInstance {
        field_offset: usize,
    },
    FieldStatic {
        field_offset: usize,
    },
    Array,
    ByteArrayView {
        kind: ByteArrayViewKind,
        big_endian: bool,
    },
}

/// Map a JDK `VarHandleByteArrayAs*$ArrayHandle` class name to its element kind.
fn byte_array_view_kind(class_name: &str) -> Option<ByteArrayViewKind> {
    match class_name {
        "java/lang/invoke/VarHandleByteArrayAsShorts$ArrayHandle" => Some(ByteArrayViewKind::Short),
        "java/lang/invoke/VarHandleByteArrayAsChars$ArrayHandle" => Some(ByteArrayViewKind::Char),
        "java/lang/invoke/VarHandleByteArrayAsInts$ArrayHandle" => Some(ByteArrayViewKind::Int),
        "java/lang/invoke/VarHandleByteArrayAsLongs$ArrayHandle" => Some(ByteArrayViewKind::Long),
        "java/lang/invoke/VarHandleByteArrayAsFloats$ArrayHandle" => Some(ByteArrayViewKind::Float),
        "java/lang/invoke/VarHandleByteArrayAsDoubles$ArrayHandle" => {
            Some(ByteArrayViewKind::Double)
        }
        _ => None,
    }
}

/// Classify a `VarHandle` by inspecting its fields structurally to determine how it performs
/// access.
pub(super) fn classify_var_handle(
    var_handle: &Value,
    mode: AccessMode,
) -> Option<VarHandleStorage> {
    let vh_ref = var_handle.as_object_ref().ok()?;

    // Plain get/set on `VarHandleByteArrayAs*$ArrayHandle` allow unaligned access.
    // Ordered and atomic modes check alignment and mode support via the JDK fallback.
    if matches!(mode, AccessMode::Get | AccessMode::Set)
        && let Some(kind) = byte_array_view_kind(vh_ref.class().name())
    {
        let big_endian = vh_ref.value("be").ok()?.as_bool().ok()?;
        return Some(VarHandleStorage::ByteArrayView { kind, big_endian });
    }

    // Array VarHandles have an `ashift` field
    if vh_ref.value("ashift").is_ok() {
        return Some(VarHandleStorage::Array);
    }

    // Field-based VarHandles have a `fieldOffset` field
    let field_offset = vh_ref.value("fieldOffset").ok()?.as_i64().ok()?;

    // Static field VarHandles have a `base` field (the Class mirror)
    if vh_ref.value("base").is_ok() {
        // Strip STATIC_FIELD_OFFSET_MASK (bit 62) set by Unsafe.staticFieldOffset0
        let offset = usize::try_from(field_offset & !(1i64 << 62)).ok()?;
        Some(VarHandleStorage::FieldStatic {
            field_offset: offset,
        })
    } else {
        let offset = usize::try_from(field_offset).ok()?;
        Some(VarHandleStorage::FieldInstance {
            field_offset: offset,
        })
    }
}

/// Returns the direct `VarHandle` wrapped by a `LazyInitializingVarHandle`, or `None` if
/// `var_handle` is not such a wrapper.
///
/// Since Java 22, a `VarHandle` for a static field created before its declaring class is
/// initialized (e.g. in that class's own static initializer) is a `LazyInitializingVarHandle`,
/// which initializes the class on first use and delegates to its `target`. Native static
/// dispatch initializes the class via `get_class`. JDK access methods receive the original
/// wrapper so their call to `target()` initializes the class before any value cast.
pub(super) fn lazy_initializing_target(var_handle: &Value) -> Result<Option<Value>> {
    let Ok(object) = var_handle.as_object_ref() else {
        return Ok(None);
    };
    if object.class().name() != "java/lang/invoke/LazyInitializingVarHandle" {
        return Ok(None);
    }
    Ok(Some(object.value("target")?))
}

/// Convert a `Value` to an i64 for numeric operations.
fn value_to_i64(value: &Value) -> Result<i64> {
    match value {
        Value::Int(i) => Ok(i64::from(*i)),
        Value::Long(l) => Ok(*l),
        _ => Err(InternalError(format!("Cannot convert {value:?} to i64"))),
    }
}

/// Apply an i64 arithmetic result, producing a `Value` matching the type of `old`.
fn apply_numeric_result(old: &Value, result: i64) -> Result<Value> {
    match old {
        Value::Int(_) =>
        {
            #[expect(clippy::cast_possible_truncation)]
            Ok(Value::Int(result as i32))
        }
        Value::Long(_) => Ok(Value::Long(result)),
        _ => Err(InternalError(format!(
            "Cannot apply numeric result to {old:?}"
        ))),
    }
}

/// A mode yields a return value and, when the operation succeeds, a new storage value.
impl AccessMode {
    /// Returns the `java.lang.invoke.VarHandle$AccessType` ordinal for this access mode.
    const fn access_type_ordinal(self) -> usize {
        match self {
            Self::Get | Self::GetVolatile | Self::GetAcquire | Self::GetOpaque => 0,
            Self::Set | Self::SetVolatile | Self::SetRelease | Self::SetOpaque => 1,
            Self::CompareAndSet
            | Self::WeakCompareAndSetPlain
            | Self::WeakCompareAndSet
            | Self::WeakCompareAndSetAcquire
            | Self::WeakCompareAndSetRelease => 2,
            Self::CompareAndExchange
            | Self::CompareAndExchangeAcquire
            | Self::CompareAndExchangeRelease => 3,
            Self::GetAndSet
            | Self::GetAndSetAcquire
            | Self::GetAndSetRelease
            | Self::GetAndAdd
            | Self::GetAndAddAcquire
            | Self::GetAndAddRelease
            | Self::GetAndBitwiseOr
            | Self::GetAndBitwiseOrRelease
            | Self::GetAndBitwiseOrAcquire
            | Self::GetAndBitwiseAnd
            | Self::GetAndBitwiseAndRelease
            | Self::GetAndBitwiseAndAcquire
            | Self::GetAndBitwiseXor
            | Self::GetAndBitwiseXorRelease
            | Self::GetAndBitwiseXorAcquire => 4,
        }
    }

    pub(super) fn read_only(self) -> bool {
        self.load_ordering().is_some()
    }

    pub(super) const fn load_ordering(self) -> Option<Ordering> {
        match self {
            Self::Get | Self::GetOpaque => Some(Ordering::Relaxed),
            Self::GetAcquire => Some(Ordering::Acquire),
            Self::GetVolatile => Some(Ordering::SeqCst),
            _ => None,
        }
    }

    pub(super) const fn store_ordering(self) -> Option<Ordering> {
        match self {
            Self::Set | Self::SetOpaque => Some(Ordering::Relaxed),
            Self::SetRelease => Some(Ordering::Release),
            Self::SetVolatile => Some(Ordering::SeqCst),
            _ => None,
        }
    }

    pub(super) const fn is_cas(self) -> bool {
        matches!(
            self,
            Self::CompareAndSet
                | Self::WeakCompareAndSet
                | Self::WeakCompareAndSetAcquire
                | Self::WeakCompareAndSetRelease
                | Self::WeakCompareAndSetPlain
                | Self::CompareAndExchange
                | Self::CompareAndExchangeAcquire
                | Self::CompareAndExchangeRelease
        )
    }

    pub(super) const fn returns_witness(self) -> bool {
        matches!(
            self,
            Self::CompareAndExchange
                | Self::CompareAndExchangeAcquire
                | Self::CompareAndExchangeRelease
        )
    }

    pub(super) fn update(
        self,
        current: Value,
        operands: &[Value],
    ) -> Result<(Option<Value>, Option<Value>)> {
        let rhs = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let replacement = match self {
            Self::Set | Self::SetVolatile | Self::SetOpaque | Self::SetRelease => {
                return Ok((None, Some(rhs.clone())));
            }
            Self::CompareAndSet
            | Self::WeakCompareAndSet
            | Self::WeakCompareAndSetAcquire
            | Self::WeakCompareAndSetRelease
            | Self::WeakCompareAndSetPlain
            | Self::CompareAndExchange
            | Self::CompareAndExchangeAcquire
            | Self::CompareAndExchangeRelease => {
                let expected = bounds::index(operands, 0, "VarHandle expected value")?;
                let matches = values_equal(&current, expected);
                let result = if matches!(
                    self,
                    Self::CompareAndExchange
                        | Self::CompareAndExchangeAcquire
                        | Self::CompareAndExchangeRelease
                ) {
                    current
                } else {
                    Value::from(matches)
                };
                return Ok((Some(result), matches.then(|| rhs.clone())));
            }
            Self::GetAndSet | Self::GetAndSetAcquire | Self::GetAndSetRelease => rhs.clone(),
            Self::GetAndAdd | Self::GetAndAddAcquire | Self::GetAndAddRelease => {
                match (&current, rhs) {
                    (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
                    (Value::Double(a), Value::Double(b)) => Value::Double(a + b),
                    _ => apply_numeric_result(
                        &current,
                        value_to_i64(&current)?.wrapping_add(value_to_i64(rhs)?),
                    )?,
                }
            }
            Self::GetAndBitwiseOr | Self::GetAndBitwiseOrAcquire | Self::GetAndBitwiseOrRelease => {
                apply_numeric_result(&current, value_to_i64(&current)? | value_to_i64(rhs)?)?
            }
            Self::GetAndBitwiseAnd
            | Self::GetAndBitwiseAndAcquire
            | Self::GetAndBitwiseAndRelease => {
                apply_numeric_result(&current, value_to_i64(&current)? & value_to_i64(rhs)?)?
            }
            Self::GetAndBitwiseXor
            | Self::GetAndBitwiseXorAcquire
            | Self::GetAndBitwiseXorRelease => {
                apply_numeric_result(&current, value_to_i64(&current)? ^ value_to_i64(rhs)?)?
            }
            _ => return Ok((Some(current), None)),
        };
        Ok((Some(current), Some(replacement)))
    }

    /// Resolve mode support before adapting arguments. A direct update also uses
    /// the returned member to preserve the access method's coordinate checks.
    pub(super) async fn resolve_member<T: Thread + 'static>(
        self,
        thread: &T,
        handle: &Value,
        storage: Option<&VarHandleStorage>,
        adapting: bool,
    ) -> Result<Option<Value>> {
        if storage.is_none() && adapting {
            thread
                .try_invoke(
                    "java/lang/invoke/VarHandle",
                    "getMethodHandle(I)Ljava/lang/invoke/MethodHandle;",
                    &[handle.clone(), Value::Int(self as i32)],
                )
                .await?;
        } else if storage.is_some() && !self.read_only() {
            let form = handle.as_object_ref()?.value("vform")?;
            if let Some(member) = cached_member_name(&form, self)? {
                return Ok(Some(member));
            }
            return thread
                .try_invoke(
                    "java/lang/invoke/VarForm",
                    "getMemberName(I)Ljava/lang/invoke/MemberName;",
                    &[form, Value::Int(self as i32)],
                )
                .await
                .map(Some);
        }
        Ok(None)
    }

    pub(super) async fn java_value<T: Thread + 'static>(self, thread: &T) -> Result<Value> {
        let class = thread
            .class("java/lang/invoke/VarHandle$AccessMode")
            .await?;
        let values = class.static_value("$VALUES")?;
        array_element_if_non_null(&values, self as usize)?
            .ok_or_else(|| InternalError(format!("VarHandle access mode {self:?} out of bounds")))
    }
}

/// Compare two values for equality using their actual `Value` types.
pub(super) fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Int(a_val), Value::Int(b_val)) => a_val == b_val,
        (Value::Long(a_val), Value::Long(b_val)) => a_val == b_val,
        (Value::Float(a_val), Value::Float(b_val)) => a_val.to_bits() == b_val.to_bits(),
        (Value::Double(a_val), Value::Double(b_val)) => a_val.to_bits() == b_val.to_bits(),
        (Value::Object(None), Value::Object(None)) => true,
        (Value::Object(Some(a_ref)), Value::Object(Some(b_ref))) => a_ref.ptr_eq(b_ref),
        _ => false,
    }
}

/// Read a single non-null element from an object array without cloning the whole array.
fn array_element_if_non_null(table: &Value, index: usize) -> Result<Option<Value>> {
    let Value::Object(Some(obj)) = table else {
        return Ok(None);
    };
    let Some(length) = obj.array_len() else {
        return Ok(None);
    };
    if index >= length {
        return Ok(None);
    }
    let element = obj.array_get_ordered(index, Ordering::Acquire)?;
    Ok((!element.is_null()).then_some(element))
}

/// Read the `MethodType` cached by the JDK for an access mode's `AccessType`.
/// Java 11/17 keep the table in `TypesAndInvokers`; newer JDKs store it on `VarHandle`.
pub(super) fn cached_access_mode_type(
    var_handle: &Value,
    access_mode: AccessMode,
) -> Result<Option<Value>> {
    let table = {
        let handle = var_handle.as_object_ref()?;
        if let Ok(table) = handle.value("methodTypeTable") {
            table
        } else {
            let invokers = handle.value("typesAndInvokers")?;
            if invokers.is_null() {
                return Ok(None);
            }
            invokers.as_object_ref()?.value("methodType_table")?
        }
    };
    array_element_if_non_null(&table, access_mode.access_type_ordinal())
}

/// Read a cached `MemberName` from `VarForm.memberName_table`.
pub(super) fn cached_member_name(form: &Value, access_mode: AccessMode) -> Result<Option<Value>> {
    let table = form.as_object_ref()?.value("memberName_table")?;
    array_element_if_non_null(&table, access_mode as usize)
}

/// Read the unbound access handle cached by the JDK. Java 11/17 keep the table
/// in `TypesAndInvokers`; newer JDKs store it on the `VarHandle` itself.
pub(super) fn cached_access_handle(
    var_handle: &Value,
    access_mode: AccessMode,
) -> Result<Option<Value>> {
    let table = {
        let handle = var_handle.as_object_ref()?;
        let form = handle.value("vform")?;
        if form.as_object_ref()?.value("memberName_table")?.is_null() {
            // Indirect handles can bind a different receiver through asDirect().
            // Leave their adapters to the JDK's toMethodHandle implementation.
            return Ok(None);
        }
        if let Ok(table) = handle.value("methodHandleTable") {
            table
        } else {
            let invokers = handle.value("typesAndInvokers")?;
            if invokers.is_null() {
                return Ok(None);
            }
            invokers.as_object_ref()?.value("methodHandle_table")?
        }
    };
    array_element_if_non_null(&table, access_mode as usize)
}
