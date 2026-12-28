use crate::bounds;
use crate::java::lang::class::{get_class_name, get_class_no_init};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{FieldAccessFlags, JAVA_11};
use ristretto_classloader::{Class, FlatReference, Reference, Value};
use ristretto_macros::async_method;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::ClassCastException;
use ristretto_types::JavaError::{
    ArrayIndexOutOfBoundsException, ArrayStoreException, NullPointerException,
    WrongMethodTypeException,
};
use ristretto_types::method_resolution::receiver_class;
use ristretto_types::{Assignable, CallSiteSignature, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Access mode categories for `VarHandle` operations.
#[derive(Debug, Clone, Copy)]
#[repr(i32)]
enum AccessMode {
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
enum ByteArrayViewKind {
    Short,
    Char,
    Int,
    Long,
    Float,
    Double,
}

impl ByteArrayViewKind {
    const fn byte_size(self) -> usize {
        match self {
            Self::Short | Self::Char => 2,
            Self::Int | Self::Float => 4,
            Self::Long | Self::Double => 8,
        }
    }
}

/// The storage type of a `VarHandle`, determined structurally from its fields.
#[derive(Debug)]
enum VarHandleStorage {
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
fn classify_var_handle(var_handle: &Value, mode: AccessMode) -> Option<VarHandleStorage> {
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
fn lazy_initializing_target(var_handle: &Value) -> Result<Option<Value>> {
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

    fn read_only(self) -> bool {
        self.load_ordering().is_some()
    }

    const fn load_ordering(self) -> Option<Ordering> {
        match self {
            Self::Get | Self::GetOpaque => Some(Ordering::Relaxed),
            Self::GetAcquire => Some(Ordering::Acquire),
            Self::GetVolatile => Some(Ordering::SeqCst),
            _ => None,
        }
    }

    const fn store_ordering(self) -> Option<Ordering> {
        match self {
            Self::Set | Self::SetOpaque => Some(Ordering::Relaxed),
            Self::SetRelease => Some(Ordering::Release),
            Self::SetVolatile => Some(Ordering::SeqCst),
            _ => None,
        }
    }

    const fn is_cas(self) -> bool {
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

    const fn returns_witness(self) -> bool {
        matches!(
            self,
            Self::CompareAndExchange
                | Self::CompareAndExchangeAcquire
                | Self::CompareAndExchangeRelease
        )
    }

    fn update(self, current: Value, operands: &[Value]) -> Result<(Option<Value>, Option<Value>)> {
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
    async fn resolve_member<T: Thread + 'static>(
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

    async fn java_value<T: Thread + 'static>(self, thread: &T) -> Result<Value> {
        let class = thread
            .class("java/lang/invoke/VarHandle$AccessMode")
            .await?;
        let values = class.static_value("$VALUES")?;
        array_element_if_non_null(&values, self as usize)?
            .ok_or_else(|| InternalError(format!("VarHandle access mode {self:?} out of bounds")))
    }

    const fn method_name(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Set => "set",
            Self::GetVolatile => "getVolatile",
            Self::SetVolatile => "setVolatile",
            Self::GetAcquire => "getAcquire",
            Self::SetRelease => "setRelease",
            Self::GetOpaque => "getOpaque",
            Self::SetOpaque => "setOpaque",
            Self::CompareAndSet => "compareAndSet",
            Self::CompareAndExchange => "compareAndExchange",
            Self::CompareAndExchangeAcquire => "compareAndExchangeAcquire",
            Self::CompareAndExchangeRelease => "compareAndExchangeRelease",
            Self::WeakCompareAndSetPlain => "weakCompareAndSetPlain",
            Self::WeakCompareAndSet => "weakCompareAndSet",
            Self::WeakCompareAndSetAcquire => "weakCompareAndSetAcquire",
            Self::WeakCompareAndSetRelease => "weakCompareAndSetRelease",
            Self::GetAndSet => "getAndSet",
            Self::GetAndSetAcquire => "getAndSetAcquire",
            Self::GetAndSetRelease => "getAndSetRelease",
            Self::GetAndAdd => "getAndAdd",
            Self::GetAndAddAcquire => "getAndAddAcquire",
            Self::GetAndAddRelease => "getAndAddRelease",
            Self::GetAndBitwiseOr => "getAndBitwiseOr",
            Self::GetAndBitwiseOrRelease => "getAndBitwiseOrRelease",
            Self::GetAndBitwiseOrAcquire => "getAndBitwiseOrAcquire",
            Self::GetAndBitwiseAnd => "getAndBitwiseAnd",
            Self::GetAndBitwiseAndRelease => "getAndBitwiseAndRelease",
            Self::GetAndBitwiseAndAcquire => "getAndBitwiseAndAcquire",
            Self::GetAndBitwiseXor => "getAndBitwiseXor",
            Self::GetAndBitwiseXorRelease => "getAndBitwiseXorRelease",
            Self::GetAndBitwiseXorAcquire => "getAndBitwiseXorAcquire",
        }
    }
}

enum ExpectedType {
    Named(&'static str),
    Class(Arc<Class>),
}

impl ExpectedType {
    fn matches_return(&self, site: &Arc<Class>) -> bool {
        match self {
            Self::Named(name) => site.name() == *name,
            Self::Class(cls) => Arc::ptr_eq(site, cls),
        }
    }

    fn matches_param(&self, site: &Arc<Class>, exact: bool, arg: &Value) -> bool {
        match self {
            Self::Named(name) => site.name() == *name,
            Self::Class(cls) => {
                Arc::ptr_eq(site, cls)
                    || (!exact
                        && !cls.is_primitive()
                        && !site.is_primitive()
                        && (arg.is_null()
                            || matches!(
                                ristretto_types::is_assignable_from_sync(cls, site),
                                Ok(Some(true))
                            )))
            }
        }
    }

    fn is_subword(&self) -> bool {
        matches!(self, Self::Named("boolean" | "byte" | "short" | "char"))
    }
}

fn primitive_var_handle_value_type(class_name: &str) -> Option<(&'static str, &'static str)> {
    if class_name.starts_with("java/lang/invoke/VarHandleBooleans$") {
        Some(("boolean", "[Z"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleBytes$") {
        Some(("byte", "[B"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleShorts$") {
        Some(("short", "[S"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleChars$") {
        Some(("char", "[C"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleInts$") {
        Some(("int", "[I"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleLongs$") {
        Some(("long", "[J"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleFloats$") {
        Some(("float", "[F"))
    } else if class_name.starts_with("java/lang/invoke/VarHandleDoubles$") {
        Some(("double", "[D"))
    } else {
        None
    }
}

fn byte_array_view_value_name(kind: ByteArrayViewKind) -> &'static str {
    match kind {
        ByteArrayViewKind::Short => "short",
        ByteArrayViewKind::Char => "char",
        ByteArrayViewKind::Int => "int",
        ByteArrayViewKind::Long => "long",
        ByteArrayViewKind::Float => "float",
        ByteArrayViewKind::Double => "double",
    }
}

/// Checks whether a direct `VarHandle` call matches its expected signature exactly (or passes a
/// `null` literal `java.lang.Void` for a non-exact reference parameter) and supports `mode`
/// without materializing `java.lang.invoke.MethodType` or calling `VarForm.getMemberName`.
#[expect(
    clippy::too_many_lines,
    reason = "handles FieldInstance, FieldStatic, Array, and ByteArrayView signature and mode validation"
)]
async fn direct_fast_signature_and_mode_ok<T: Thread + 'static>(
    thread: &T,
    handle: &Value,
    storage: &VarHandleStorage,
    mode: AccessMode,
    sig: &CallSiteSignature,
    exact: bool,
    operands: &[Value],
) -> Result<bool> {
    let class_name = {
        let obj = handle.as_object_ref()?;
        obj.class().name().to_owned()
    };

    let mut coords: [Option<ExpectedType>; 2] = [None, None];
    let mut coord_count = 0usize;
    let value_type = match storage {
        VarHandleStorage::FieldInstance { .. } => {
            let receiver_val = handle.as_object_ref()?.value("receiverType")?;
            if receiver_val.is_null() {
                return Ok(false);
            }
            coords[0] = Some(ExpectedType::Class(
                get_class_no_init(thread, &receiver_val).await?,
            ));
            coord_count = 1;
            if class_name.starts_with("java/lang/invoke/VarHandleReferences$") {
                let field_val = handle.as_object_ref()?.value("fieldType")?;
                if field_val.is_null() {
                    return Ok(false);
                }
                ExpectedType::Class(get_class_no_init(thread, &field_val).await?)
            } else if let Some((prim, _)) = primitive_var_handle_value_type(&class_name) {
                ExpectedType::Named(prim)
            } else {
                return Ok(false);
            }
        }
        VarHandleStorage::FieldStatic { .. } => {
            if class_name.starts_with("java/lang/invoke/VarHandleReferences$") {
                let field_val = handle.as_object_ref()?.value("fieldType")?;
                if field_val.is_null() {
                    return Ok(false);
                }
                ExpectedType::Class(get_class_no_init(thread, &field_val).await?)
            } else if let Some((prim, _)) = primitive_var_handle_value_type(&class_name) {
                ExpectedType::Named(prim)
            } else {
                return Ok(false);
            }
        }
        VarHandleStorage::Array => {
            if class_name.starts_with("java/lang/invoke/VarHandleReferences$") {
                let arr_val = handle.as_object_ref()?.value("arrayType")?;
                let comp_val = handle.as_object_ref()?.value("componentType")?;
                if arr_val.is_null() || comp_val.is_null() {
                    return Ok(false);
                }
                coords[0] = Some(ExpectedType::Class(
                    get_class_no_init(thread, &arr_val).await?,
                ));
                coords[1] = Some(ExpectedType::Named("int"));
                coord_count = 2;
                ExpectedType::Class(get_class_no_init(thread, &comp_val).await?)
            } else if let Some((prim, arr_name)) = primitive_var_handle_value_type(&class_name) {
                coords[0] = Some(ExpectedType::Named(arr_name));
                coords[1] = Some(ExpectedType::Named("int"));
                coord_count = 2;
                ExpectedType::Named(prim)
            } else {
                return Ok(false);
            }
        }
        VarHandleStorage::ByteArrayView { kind, .. } => {
            coords[0] = Some(ExpectedType::Named("[B"));
            coords[1] = Some(ExpectedType::Named("int"));
            coord_count = 2;
            ExpectedType::Named(byte_array_view_value_name(*kind))
        }
    };

    // Delegate subword CAS / atomic updates to the JDK member path for exact semantics.
    if mode as i32 >= AccessMode::CompareAndSet as i32 && value_type.is_subword() {
        return Ok(false);
    }

    let (expected_value_args, ret_ok) = if mode.load_ordering().is_some() {
        (0usize, value_type.matches_return(&sig.return_type))
    } else if mode.store_ordering().is_some() {
        (1usize, sig.return_type.name() == "void")
    } else if mode.is_cas() {
        let ret = if mode.returns_witness() {
            value_type.matches_return(&sig.return_type)
        } else {
            sig.return_type.name() == "boolean"
        };
        (2usize, ret)
    } else {
        (1usize, value_type.matches_return(&sig.return_type))
    };

    let expected_total = coord_count + expected_value_args;
    if !ret_ok || sig.parameter_types.len() != expected_total || operands.len() != expected_total {
        return Ok(false);
    }

    for (idx, coord_opt) in coords.iter().take(coord_count).enumerate() {
        let (Some(coord), Some(site_p), Some(arg_v)) = (
            coord_opt.as_ref(),
            sig.parameter_types.get(idx),
            operands.get(idx),
        ) else {
            return Ok(false);
        };
        if !coord.matches_param(site_p, exact, arg_v) {
            return Ok(false);
        }
    }
    for offset in 0..expected_value_args {
        let idx = coord_count + offset;
        let (Some(site_p), Some(arg_v)) = (sig.parameter_types.get(idx), operands.get(idx)) else {
            return Ok(false);
        };
        if !value_type.matches_param(site_p, exact, arg_v) {
            return Ok(false);
        }
    }

    // Verify mode support directly on `vform.implClass` (JDK 17+) without invoking
    // `VarForm.getMemberName` or `MethodHandles$Lookup.resolveOrNull`. On JDK 11 (no
    // `implClass` field) or unsupported modes, fall back to the slow path for exact JDK
    // `UnsupportedOperationException` diagnostics.
    if !mode.read_only() {
        let form = handle.as_object_ref()?.value("vform")?;
        let Ok(impl_class_val) = form.as_object_ref().and_then(|o| o.value("implClass")) else {
            return Ok(false);
        };
        if impl_class_val.is_null() {
            return Ok(false);
        }
        let impl_cls = get_class_no_init(thread, &impl_class_val).await?;
        let method_name = mode.method_name();
        let mut cur = Some(impl_cls);
        let mut supported = false;
        while let Some(cls) = cur {
            if cls
                .methods()
                .iter()
                .any(|m| m.is_static() && m.name() == method_name)
            {
                supported = true;
                break;
            }
            cur = cls.parent()?;
        }
        if !supported {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Materializes a `java.lang.invoke.MethodType` from a pre-resolved [`CallSiteSignature`] on
/// the slow adapting / mismatch path.
async fn materialize_method_type<T: Thread + 'static>(
    thread: &T,
    sig: &CallSiteSignature,
) -> Result<Value> {
    let return_mirror = sig.return_type.to_object(thread).await?;
    let method_type_class = thread.class("java/lang/invoke/MethodType").await?;
    let Some((first_param, rest_params)) = sig.parameter_types.split_first() else {
        let method = method_type_class.try_get_method(
            "methodType",
            "(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
        )?;
        return thread
            .try_execute(&method_type_class, &method, &[return_mirror])
            .await;
    };
    let first_mirror = first_param.to_object(thread).await?;
    let mut rest_mirrors = Vec::with_capacity(rest_params.len());
    for param in rest_params {
        rest_mirrors.push(param.to_object(thread).await?);
    }
    let class_array = thread.class("[Ljava/lang/Class;").await?;
    let reference = Reference::try_from((class_array, rest_mirrors))?;
    let rest_array =
        Value::try_new_object_async(thread.vm()?.garbage_collector(), reference).await?;
    let method = method_type_class.try_get_method(
        "methodType",
        "(Ljava/lang/Class;Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
    )?;
    thread
        .try_execute(
            &method_type_class,
            &method,
            &[return_mirror, first_mirror, rest_array],
        )
        .await
}

fn wrapper(primitive: &str) -> Option<(&'static str, char)> {
    Some(match primitive {
        "boolean" => ("Boolean", 'Z'),
        "byte" => ("Byte", 'B'),
        "char" => ("Character", 'C'),
        "short" => ("Short", 'S'),
        "int" => ("Integer", 'I'),
        "long" => ("Long", 'J'),
        "float" => ("Float", 'F'),
        "double" => ("Double", 'D'),
        _ => return None,
    })
}

#[expect(
    clippy::cast_precision_loss,
    reason = "JVM widening rounds to the target precision"
)]
fn widen_primitive(value: Value, target: &str) -> Result<Value> {
    match (value, target) {
        (Value::Int(n), "byte" | "short" | "char" | "int" | "boolean") => Ok(Value::Int(n)),
        (Value::Int(n), "long") => Ok(Value::Long(i64::from(n))),
        (Value::Int(n), "float") => Ok(Value::Float(n as f32)),
        (Value::Int(n), "double") => Ok(Value::Double(f64::from(n))),
        (Value::Long(n), "float") => Ok(Value::Float(n as f32)),
        (Value::Long(n), "double") => Ok(Value::Double(n as f64)),
        (Value::Float(n), "double") => Ok(Value::Double(f64::from(n))),
        (value, _) => Err(InternalError(format!(
            "Invalid widening from {value} to {target}"
        ))),
    }
}

async fn adapt_value<T: Thread + 'static>(
    thread: &T,
    source: &Value,
    target: &Value,
    value: Option<Value>,
) -> Result<Option<Value>> {
    if values_equal(source, target) {
        return Ok(value);
    }
    let source_name = get_class_name(&*source.as_object_ref()?)?;
    let target_name = get_class_name(&*target.as_object_ref()?)?;
    if target_name == "void" {
        return Ok(None);
    }
    let Some(mut value) = value else {
        return Ok(Some(match target_name.as_str() {
            "float" => Value::Float(0.0),
            "double" => Value::Double(0.0),
            "long" => Value::Long(0),
            name if wrapper(name).is_some() => Value::Int(0),
            _ => Value::Object(None),
        }));
    };
    if let Some((name, descriptor)) = wrapper(&source_name) {
        if wrapper(&target_name).is_some() {
            // MethodType.isConvertibleTo already checked the Java widening rules.
            return Ok(Some(widen_primitive(value, &target_name)?));
        }
        value = thread
            .try_invoke(
                &format!("java/lang/{name}"),
                &format!("valueOf({descriptor})Ljava/lang/{name};"),
                &[value],
            )
            .await?;
    }
    if let Some((name, descriptor)) = wrapper(&target_name) {
        let value = thread
            .try_invoke(
                "sun/invoke/util/ValueConversions",
                &format!("unbox{name}(Ljava/lang/Object;Z){descriptor}"),
                &[value, Value::from(false)],
            )
            .await?;
        return Ok(Some(value));
    }
    if !value.is_null() {
        let source = receiver_class(thread, &value).await?;
        let target = get_class_no_init(thread, target).await?;
        if !target.is_assignable_from(thread, &source).await? {
            return Err(ClassCastException {
                source_class_name: source.name().replace('/', "."),
                target_class_name: target.name().replace('/', "."),
            }
            .into());
        }
    }
    Ok(Some(value))
}

fn signature(method_type: &Value) -> Result<(Vec<Value>, Value)> {
    let object = method_type.as_object_ref()?;
    let params = object.value("ptypes")?;
    let array = params.as_reference()?;
    Ok((array.as_class_vec_ref()?.1, object.value("rtype")?))
}

// Use the JDK atomic accessor for subword operands. Verified bytecode can pass any JVM int,
// and the accessor narrows the expected value, replacement and witness at different stages.
fn has_subword_operand(method_type: &Value) -> Result<bool> {
    let parameters = method_type.as_object_ref()?.value("ptypes")?;
    let parameters = parameters.as_reference()?;
    let (_, types) = parameters.as_class_vec_ref()?;
    let value_type = types
        .last()
        .ok_or_else(|| InternalError("Missing atomic operand type".into()))?;
    Ok(matches!(
        get_class_name(&*value_type.as_object_ref()?)?.as_str(),
        "boolean" | "byte" | "short" | "char"
    ))
}

/// Direct access methods erase reference types but retain each primitive type.
fn same_erasure(first: &Value, second: &Value) -> Result<bool> {
    if values_equal(first, second) {
        return Ok(true);
    }
    let is_reference = |mirror: &Value| -> Result<bool> {
        let name = get_class_name(&*mirror.as_object_ref()?)?;
        Ok(name != "void" && wrapper(&name).is_none())
    };
    Ok(is_reference(first)? && is_reference(second)?)
}

fn same_parameter_erasure(sources: &[Value], targets: &[Value]) -> Result<bool> {
    for (source, target) in sources.iter().zip(targets) {
        if !same_erasure(source, target)? {
            return Ok(false);
        }
    }
    Ok(sources.len() == targets.len())
}

/// Convert operands before accessing storage. When several conversions are needed,
/// an asType adapter on an argument collector runs the filters in JDK order.
async fn adapt_operands<T: Thread + 'static>(
    thread: &Arc<T>,
    site: &Value,
    sources: &[Value],
    target_type: &Value,
    targets: &[Value],
    operands: &mut [Value],
) -> Result<()> {
    let mut conversions = operands
        .iter_mut()
        .zip(sources)
        .zip(targets)
        .filter(|((_, source), target)| !values_equal(source, target));
    let Some(((operand, source), target)) = conversions.next() else {
        return Ok(());
    };
    if conversions.next().is_none() {
        *operand = adapt_value(&**thread, source, target, Some(operand.clone()))
            .await?
            .ok_or_else(|| InternalError("Void argument".into()))?;
        return Ok(());
    }
    let collector = thread
        .try_invoke(
            "java/lang/invoke/MethodHandleImpl",
            "varargsArray(I)Ljava/lang/invoke/MethodHandle;",
            &[Value::Int(i32::try_from(operands.len())?)],
        )
        .await?;
    let array_class = collector
        .as_object_ref()?
        .value("type")?
        .as_object_ref()?
        .value("rtype")?;
    let collector_type = async |ty: &Value| {
        thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "changeReturnType(Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[ty.clone(), array_class.clone()],
            )
            .await
    };
    let collector = thread
        .try_invoke(
            "java/lang/invoke/MethodHandle",
            "asType(Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/MethodHandle;",
            &[collector, collector_type(target_type).await?],
        )
        .await?;
    let mut invocation = Parameters::default();
    invocation.push(collector);
    for arg in operands.iter() {
        invocation.push(arg.clone());
    }
    invocation.set_call_site_type(collector_type(site).await?);
    let collected = super::methodhandle::invoke(thread.clone(), invocation)
        .await?
        .ok_or_else(|| InternalError("Argument collector returned void".into()))?;
    let (_, values) = collected.as_class_vec_ref()?;
    for ((arg, ty), value) in operands.iter_mut().zip(targets).zip(values.iter()) {
        *arg = if wrapper(&get_class_name(&*ty.as_object_ref()?)?).is_some() {
            value.as_object_ref()?.value("value")?
        } else {
            value.clone()
        };
    }
    Ok(())
}

async fn resolve_access_mode_type<T: Thread + 'static>(
    thread: &T,
    var_handle: &Value,
    mode: AccessMode,
) -> Result<(Value, Option<Value>)> {
    if let Some(cached) = cached_access_mode_type(var_handle, mode)? {
        return Ok((cached, None));
    }
    let value = mode.java_value(thread).await?;
    let resolved = thread
        .try_invoke(
            "java/lang/invoke/VarHandle",
            "accessModeType(Ljava/lang/invoke/VarHandle$AccessMode;)Ljava/lang/invoke/MethodType;",
            &[var_handle.clone(), value.clone()],
        )
        .await?;
    Ok((resolved, Some(value)))
}

#[expect(
    clippy::too_many_lines,
    reason = "handles direct zero-MethodType fast path plus full signature-polymorphic adaptation and dispatch"
)]
#[async_method]
async fn invoke_var_handle_access_mode<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
    mode: AccessMode,
) -> Result<Option<Value>> {
    let mut call_site = parameters.take_call_site_type();
    let call_site_sig = parameters.take_call_site_signature();
    let mut args = parameters.into_vec();
    let original = bounds::index(&args, 0, "VarHandle receiver")?.clone();
    let handle = lazy_initializing_target(&original)?.unwrap_or_else(|| original.clone());
    let storage = classify_var_handle(&handle, mode);

    // Zero-MethodType fast path for direct field/array/byte-array-view VarHandles whose call-site
    // signature matches directly (avoiding `MethodType`, `VarHandle.accessModeType`, and
    // `VarForm.getMemberName` overhead during cold startup).
    if call_site.is_none()
        && let Some(sig) = &call_site_sig
        && let Some(direct_storage) = &storage
    {
        let exact = original
            .as_object_ref()?
            .value("exact")
            .is_ok_and(|v| v.as_bool().unwrap_or(false));
        let operands = bounds::range_from(&args, 1.., "VarHandle operands")?;
        if direct_fast_signature_and_mode_ok(
            &**thread,
            &handle,
            direct_storage,
            mode,
            sig,
            exact,
            operands,
        )
        .await?
        {
            return match direct_storage {
                VarHandleStorage::FieldInstance { field_offset } => {
                    dispatch_field_instance(mode, *field_offset, operands)
                }
                VarHandleStorage::FieldStatic { field_offset } => {
                    dispatch_field_static(
                        &**thread,
                        mode,
                        &handle,
                        *field_offset,
                        operands,
                        !values_equal(&original, &handle),
                    )
                    .await
                }
                VarHandleStorage::Array => dispatch_array(&**thread, mode, operands).await,
                VarHandleStorage::ByteArrayView { kind, big_endian } => {
                    dispatch_byte_array_view(thread, mode, *kind, *big_endian, operands).await
                }
            };
        }
    }

    if call_site.is_none()
        && let Some(sig) = &call_site_sig
    {
        call_site = Some(materialize_method_type(&**thread, sig).await?);
    }

    let mut return_types = None;

    let (target_type, mode_value) = resolve_access_mode_type(&**thread, &original, mode).await?;
    let mismatch = call_site.filter(|site| !values_equal(site, &target_type));
    if mismatch.is_some()
        && original
            .as_object_ref()?
            .value("exact")
            .is_ok_and(|v| v.as_bool().unwrap_or(false))
    {
        return Err(
            WrongMethodTypeException("Expected exact VarHandle access mode type".into()).into(),
        );
    }
    let direct_member = mode
        .resolve_member(&**thread, &handle, storage.as_ref(), mismatch.is_some())
        .await?;
    if let Some(site) = mismatch {
        let (sources, site_return) = signature(&site)?;
        let (targets, actual_return) = signature(&target_type)?;
        let discard = get_class_name(&*site_return.as_object_ref()?)? == "void";
        let trivially_convertible = (discard || same_erasure(&actual_return, &site_return)?)
            && same_parameter_erasure(&sources, &targets)?;
        if !trivially_convertible {
            let convertible = thread
                .try_invoke(
                    "java/lang/invoke/MethodType",
                    "isConvertibleTo(Ljava/lang/invoke/MethodType;)Z",
                    &[target_type.clone(), site.clone()],
                )
                .await?;
            if !convertible.as_bool()? {
                return Err(WrongMethodTypeException(
                    "Cannot adapt VarHandle access mode type".into(),
                )
                .into());
            }
        }
        // The direct JDK entry checks the receiver, index, and values in the order
        // required by the access mode. An asType adapter casts arguments earlier.
        if let Some(member) = &direct_member
            // Plain array assignment casts the value before checking the destination.
            && !matches!((&storage, mode), (Some(VarHandleStorage::Array), AccessMode::Set))
            && let Some(last) = targets.last()
            && wrapper(&get_class_name(&*last.as_object_ref()?)?).is_none()
            && trivially_convertible
        {
            // Static accessors call target() on the original lazy wrapper before casting.
            let result =
                super::methodhandle::call_method_handle_target(thread.clone(), member, args)
                    .await?;
            return if discard {
                Ok(None)
            } else {
                adapt_value(&**thread, &actual_return, &site_return, Some(result)).await
            };
        }
        let operands = args
            .get_mut(1..)
            .ok_or_else(|| InternalError("Missing VarHandle receiver".into()))?;
        adapt_operands(thread, &site, &sources, &target_type, &targets, operands).await?;
        return_types = Some((actual_return, site_return));
    }
    let result = if let Some(member) = direct_member
        && mode as i32 >= AccessMode::CompareAndSet as i32
        && has_subword_operand(&target_type)?
    {
        Some(super::methodhandle::call_method_handle_target(thread.clone(), &member, args).await?)
    } else {
        let operands = bounds::range_from(&args, 1.., "VarHandle operands")?;
        match storage {
            Some(VarHandleStorage::FieldInstance { field_offset }) => {
                dispatch_field_instance(mode, field_offset, operands)
            }
            Some(VarHandleStorage::FieldStatic { field_offset }) => {
                dispatch_field_static(
                    &**thread,
                    mode,
                    &handle,
                    field_offset,
                    operands,
                    !values_equal(&original, &handle),
                )
                .await
            }
            Some(VarHandleStorage::Array) => dispatch_array(&**thread, mode, operands).await,
            Some(VarHandleStorage::ByteArrayView { kind, big_endian }) => {
                dispatch_byte_array_view(thread, mode, kind, big_endian, operands).await
            }
            None => invoke_via_method_handle(thread, args, mode, mode_value).await,
        }?
    };
    if let Some((source, target)) = return_types {
        adapt_value(&**thread, &source, &target, result).await
    } else {
        Ok(result)
    }
}

async fn dispatch_field_static<T: Thread + 'static>(
    thread: &T,
    mode: AccessMode,
    handle: &Value,
    field_offset: usize,
    operands: &[Value],
    initialize: bool,
) -> Result<Option<Value>> {
    let base = handle.as_object_ref()?.value("base")?;
    // Only the lazy wrapper supplies an initialization barrier. Older factories can
    // initialize a lookup class without initializing the interface declaring the field.
    let class = if initialize {
        crate::java::lang::class::get_class(thread, &base).await?
    } else {
        get_class_no_init(thread, &base).await?
    };
    let (field, storage) = class.static_field_value(field_offset)?;
    let is_volatile = field.access_flags().contains(FieldAccessFlags::VOLATILE);
    if let Some(ordering) = mode.load_ordering() {
        let ord = if is_volatile {
            Ordering::SeqCst
        } else {
            ordering
        };
        return Ok(Some(storage.load_ordered(ord)?));
    }
    if let Some(ordering) = mode.store_ordering() {
        let value = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let checked = field.checked_value(value.clone())?;
        let ord = if is_volatile {
            Ordering::SeqCst
        } else {
            ordering
        };
        storage.store_ordered(checked, ord)?;
        return Ok(None);
    }
    if mode.is_cas() {
        let expected = bounds::index(operands, 0, "VarHandle expected value")?;
        let replacement = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let checked = field.checked_value(replacement.clone())?;
        let (witness, succeeded) = storage.compare_exchange(expected, checked)?;
        let result = if mode.returns_witness() {
            witness
        } else {
            Value::from(succeeded)
        };
        return Ok(Some(result));
    }
    let mut current = storage.load_ordered(Ordering::SeqCst)?;
    loop {
        let (result, new) = mode.update(current.clone(), operands)?;
        let Some(replacement) = new else {
            return Ok(result);
        };
        let checked = field.checked_value(replacement)?;
        let (witness, succeeded) = storage.compare_exchange(&current, checked)?;
        if succeeded {
            return Ok(result);
        }
        current = witness;
    }
}

fn dispatch_field_instance(
    mode: AccessMode,
    offset: usize,
    args: &[Value],
) -> Result<Option<Value>> {
    let (target, operands) = args
        .split_first()
        .ok_or_else(|| InternalError("Missing VarHandle receiver".into()))?;
    if target.is_null() {
        return Err(NullPointerException(None).into());
    }
    let slot = target
        .as_object_ref()?
        .class()
        .instance_layout()?
        .slot_for_byte_offset(offset)
        .ok_or_else(|| InternalError(format!("Invalid instance field byte offset {offset}")))?;
    if let Some(ordering) = mode.load_ordering() {
        return Ok(Some(target.as_object_ref()?.value_ordered(slot, ordering)?));
    }
    if let Some(ordering) = mode.store_ordering() {
        let value = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        target
            .as_object_mut()?
            .set_value_ordered(slot, value.clone(), ordering)?;
        return Ok(None);
    }
    let object = target.as_object_ref()?;
    if mode.is_cas() {
        let expected = bounds::index(operands, 0, "VarHandle expected value")?;
        let replacement = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let (witness, succeeded) =
            object.compare_exchange_slot(slot, expected, replacement.clone())?;
        let result = if mode.returns_witness() {
            witness
        } else {
            Value::from(succeeded)
        };
        return Ok(Some(result));
    }
    let mut current = object.value_ordered(slot, Ordering::SeqCst)?;
    loop {
        let (result, new) = mode.update(current.clone(), operands)?;
        let Some(replacement) = new else {
            return Ok(result);
        };
        let (witness, succeeded) = object.compare_exchange_slot(slot, &current, replacement)?;
        if succeeded {
            return Ok(result);
        }
        current = witness;
    }
}

async fn dispatch_array<T: Thread + 'static>(
    thread: &T,
    mode: AccessMode,
    args: &[Value],
) -> Result<Option<Value>> {
    let [target, index, operands @ ..] = args else {
        return Err(InternalError("Missing VarHandle array coordinates".into()));
    };
    if target.is_null() {
        return Err(NullPointerException(None).into());
    }
    let index = index.as_i32()?;
    let Value::Object(Some(obj)) = target else {
        return Err(InternalError("Expected array".into()));
    };
    let Some(length) = obj.array_len() else {
        return Err(InternalError("Expected array".into()));
    };
    let Ok(idx) = usize::try_from(index) else {
        return Err(ArrayIndexOutOfBoundsException { index, length }.into());
    };
    if idx >= length {
        return Err(ArrayIndexOutOfBoundsException { index, length }.into());
    }
    if let Some(ordering) = mode.load_ordering() {
        return Ok(Some(obj.array_get_ordered(idx, ordering)?));
    }
    let array_class = match &*target.as_reference()? {
        FlatReference::Array(a) => Some(a.class.clone()),
        _ => None,
    };
    if let Some(class) = array_class
        && let Some(new) = operands.last().filter(|v| !v.is_null())
    {
        let loader = thread.vm()?.class_loader().read().await.clone();
        let component = loader
            .array_component_class(&class)
            .await?
            .ok_or_else(|| InternalError("Missing array component class".into()))?;
        let component = thread.resolve_class(&component, false).await?;
        let source = receiver_class(thread, new).await?;
        if !component.is_assignable_from(thread, &source).await? {
            return Err(ArrayStoreException(source.name().to_owned()).into());
        }
    }
    if let Some(ordering) = mode.store_ordering() {
        let value = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        obj.array_set_ordered(idx, value.clone(), ordering)?;
        return Ok(None);
    }
    if mode.is_cas() {
        let expected = bounds::index(operands, 0, "VarHandle expected value")?;
        let replacement = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let (witness, succeeded) =
            obj.array_compare_exchange(idx, expected, replacement.clone())?;
        let result = if mode.returns_witness() {
            witness
        } else {
            Value::from(succeeded)
        };
        return Ok(Some(result));
    }
    let mut current = obj.array_get_ordered(idx, Ordering::SeqCst)?;
    loop {
        let (result, new) = mode.update(current.clone(), operands)?;
        let Some(replacement) = new else {
            return Ok(result);
        };
        let (witness, succeeded) = obj.array_compare_exchange(idx, &current, replacement)?;
        if succeeded {
            return Ok(result);
        }
        current = witness;
    }
}

fn valid_byte_array_view_index(index: i32, length: usize, byte_size: usize) -> Option<usize> {
    let valid_length = length.saturating_sub(byte_size - 1);
    let idx = usize::try_from(index).ok()?;
    (idx < valid_length).then_some(idx)
}

async fn byte_array_view_oob_error<T: Thread + 'static>(
    thread: &Arc<T>,
    index: i32,
    length: usize,
    byte_size: usize,
) -> ristretto_types::Error {
    let valid_length = i64::try_from(length)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(byte_size - 1).unwrap_or(0));
    let is_java_11 = thread
        .vm()
        .is_ok_and(|vm| vm.java_class_file_version() <= &JAVA_11);
    if is_java_11 || valid_length < 0 {
        let class_name = if is_java_11 {
            // JDK 11 passes a null formatter to Preconditions.checkIndex, throwing
            // IndexOutOfBoundsException rather than ArrayIndexOutOfBoundsException.
            "java/lang/IndexOutOfBoundsException"
        } else {
            "java/lang/ArrayIndexOutOfBoundsException"
        };
        let message = format!("Index {index} out of bounds for length {valid_length}");
        if let Ok(message_value) = message.to_object(thread).await
            && let Ok(throwable) = thread
                .object(class_name, "Ljava/lang/String;", &[message_value])
                .await
        {
            return ristretto_types::Error::Throwable(throwable);
        }
    }
    ArrayIndexOutOfBoundsException {
        index,
        length: length.saturating_sub(byte_size - 1),
    }
    .into()
}

fn decode_byte_array_view(
    kind: ByteArrayViewKind,
    big_endian: bool,
    slice: &[u8],
) -> Result<Value> {
    match kind {
        ByteArrayViewKind::Short => {
            let bytes: [u8; 2] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view short slice".into()))?;
            let value = if big_endian {
                i16::from_be_bytes(bytes)
            } else {
                i16::from_le_bytes(bytes)
            };
            Ok(Value::Int(i32::from(value)))
        }
        ByteArrayViewKind::Char => {
            let bytes: [u8; 2] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view char slice".into()))?;
            let value = if big_endian {
                u16::from_be_bytes(bytes)
            } else {
                u16::from_le_bytes(bytes)
            };
            Ok(Value::Int(i32::from(value)))
        }
        ByteArrayViewKind::Int => {
            let bytes: [u8; 4] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view int slice".into()))?;
            let value = if big_endian {
                i32::from_be_bytes(bytes)
            } else {
                i32::from_le_bytes(bytes)
            };
            Ok(Value::Int(value))
        }
        ByteArrayViewKind::Long => {
            let bytes: [u8; 8] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view long slice".into()))?;
            let value = if big_endian {
                i64::from_be_bytes(bytes)
            } else {
                i64::from_le_bytes(bytes)
            };
            Ok(Value::Long(value))
        }
        ByteArrayViewKind::Float => {
            let bytes: [u8; 4] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view float slice".into()))?;
            let bits = if big_endian {
                u32::from_be_bytes(bytes)
            } else {
                u32::from_le_bytes(bytes)
            };
            Ok(Value::Float(f32::from_bits(bits)))
        }
        ByteArrayViewKind::Double => {
            let bytes: [u8; 8] = slice
                .try_into()
                .map_err(|_| InternalError("Invalid byte array view double slice".into()))?;
            let bits = if big_endian {
                u64::from_be_bytes(bytes)
            } else {
                u64::from_le_bytes(bytes)
            };
            Ok(Value::Double(f64::from_bits(bits)))
        }
    }
}

fn encode_byte_array_view(
    kind: ByteArrayViewKind,
    big_endian: bool,
    operand: &Value,
    slice: &mut [u8],
) -> Result<()> {
    match kind {
        ByteArrayViewKind::Short => {
            #[expect(clippy::cast_possible_truncation)]
            let value = operand.as_i32()? as i16;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Char => {
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let value = operand.as_i32()? as u16;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Int => {
            let value = operand.as_i32()?;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Long => {
            let value = operand.as_i64()?;
            let bytes = if big_endian {
                value.to_be_bytes()
            } else {
                value.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Float => {
            let bits = operand.as_f32()?.to_bits();
            let bytes = if big_endian {
                bits.to_be_bytes()
            } else {
                bits.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
        ByteArrayViewKind::Double => {
            let bits = operand.as_f64()?.to_bits();
            let bytes = if big_endian {
                bits.to_be_bytes()
            } else {
                bits.to_le_bytes()
            };
            slice.copy_from_slice(&bytes);
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "handles 2/4/8-byte aligned and unaligned atomic byte-array view reads and writes"
)]
async fn dispatch_byte_array_view<T: Thread + 'static>(
    thread: &Arc<T>,
    mode: AccessMode,
    kind: ByteArrayViewKind,
    big_endian: bool,
    args: &[Value],
) -> Result<Option<Value>> {
    let [target, index, operands @ ..] = args else {
        return Err(InternalError(
            "Missing VarHandle byte array view coordinates".into(),
        ));
    };
    if target.is_null() {
        return Err(NullPointerException(None).into());
    }
    let index = index.as_i32()?;
    let byte_size = kind.byte_size();

    match mode {
        AccessMode::Get => {
            let Value::Object(Some(obj)) = target else {
                return Err(InternalError("Expected byte array".into()));
            };
            let length = {
                let reference = obj.as_reference()?;
                match &reference {
                    FlatReference::ByteArray(_) => obj
                        .primitive_array_byte_len()
                        .ok_or_else(|| InternalError("Expected byte array".into()))?,
                    other => {
                        return Err(ClassCastException {
                            source_class_name: other.class_name()?.replace('/', "."),
                            target_class_name: "[B".to_owned(),
                        }
                        .into());
                    }
                }
            };
            if let Some(idx) = valid_byte_array_view_index(index, length, byte_size) {
                let mut stack_buf = [0u8; 8];
                let slice = match byte_size {
                    2 => {
                        let bytes = obj
                            .read_primitive_bytes_ordered::<2>(idx, Ordering::Relaxed, false)?
                            .ok_or_else(|| InternalError("Expected byte array".into()))?;
                        let dst =
                            bounds::range_to_mut(&mut stack_buf, ..2, "byte array view read")?;
                        dst.copy_from_slice(&bytes);
                        bounds::range_to(&stack_buf, ..2, "byte array view read")?
                    }
                    4 => {
                        let bytes = obj
                            .read_primitive_bytes_ordered::<4>(idx, Ordering::Relaxed, false)?
                            .ok_or_else(|| InternalError("Expected byte array".into()))?;
                        let dst =
                            bounds::range_to_mut(&mut stack_buf, ..4, "byte array view read")?;
                        dst.copy_from_slice(&bytes);
                        bounds::range_to(&stack_buf, ..4, "byte array view read")?
                    }
                    8 => {
                        let bytes = obj
                            .read_primitive_bytes_ordered::<8>(idx, Ordering::Relaxed, false)?
                            .ok_or_else(|| InternalError("Expected byte array".into()))?;
                        stack_buf.copy_from_slice(&bytes);
                        &stack_buf[..]
                    }
                    _ => return Err(InternalError("Invalid byte array view width".into())),
                };
                let value = decode_byte_array_view(kind, big_endian, slice)?;
                return Ok(Some(value));
            }
            Err(byte_array_view_oob_error(thread, index, length, byte_size).await)
        }
        AccessMode::Set => {
            let operand = operands
                .last()
                .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
            let Value::Object(Some(obj)) = target else {
                return Err(InternalError("Expected byte array".into()));
            };
            let length = {
                let reference = obj.as_reference()?;
                match &reference {
                    FlatReference::ByteArray(_) => obj
                        .primitive_array_byte_len()
                        .ok_or_else(|| InternalError("Expected byte array".into()))?,
                    other => {
                        return Err(ClassCastException {
                            source_class_name: other.class_name()?.replace('/', "."),
                            target_class_name: "[B".to_owned(),
                        }
                        .into());
                    }
                }
            };
            if let Some(idx) = valid_byte_array_view_index(index, length, byte_size) {
                let mut stack_buf = [0u8; 8];
                let slice =
                    bounds::range_to_mut(&mut stack_buf, ..byte_size, "byte array view write")?;
                encode_byte_array_view(kind, big_endian, operand, slice)?;
                match byte_size {
                    2 => {
                        let bytes: [u8; 2] =
                            bounds::range_to(&stack_buf, ..2, "byte array view write")?
                                .try_into()
                                .map_err(|_| {
                                    InternalError("Invalid byte array view short slice".into())
                                })?;
                        obj.write_primitive_bytes_ordered(idx, bytes, Ordering::Relaxed, false)?;
                    }
                    4 => {
                        let bytes: [u8; 4] =
                            bounds::range_to(&stack_buf, ..4, "byte array view write")?
                                .try_into()
                                .map_err(|_| {
                                    InternalError("Invalid byte array view int slice".into())
                                })?;
                        obj.write_primitive_bytes_ordered(idx, bytes, Ordering::Relaxed, false)?;
                    }
                    8 => {
                        obj.write_primitive_bytes_ordered(
                            idx,
                            stack_buf,
                            Ordering::Relaxed,
                            false,
                        )?;
                    }
                    _ => return Err(InternalError("Invalid byte array view width".into())),
                }
                return Ok(None);
            }
            Err(byte_array_view_oob_error(thread, index, length, byte_size).await)
        }
        _ => Err(InternalError(format!(
            "Unsupported byte array view fast-path mode: {mode:?}"
        ))),
    }
}

/// Compare two values for equality using their actual `Value` types.
fn values_equal(a: &Value, b: &Value) -> bool {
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
fn cached_access_mode_type(var_handle: &Value, access_mode: AccessMode) -> Result<Option<Value>> {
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
fn cached_member_name(form: &Value, access_mode: AccessMode) -> Result<Option<Value>> {
    let table = form.as_object_ref()?.value("memberName_table")?;
    array_element_if_non_null(&table, access_mode as usize)
}

/// Read the unbound access handle cached by the JDK together with the direct `VarHandle` receiver
/// expected by that handle (`asDirect()`). Java 11/17 keep the table in `TypesAndInvokers`; newer
/// JDKs store it on the `VarHandle` itself.
fn cached_access_handle(
    var_handle: &Value,
    access_mode: AccessMode,
) -> Result<Option<(Value, Value)>> {
    let (table, direct_receiver) = {
        let handle = var_handle.as_object_ref()?;
        let direct_receiver = if handle.class().name() == "java/lang/invoke/IndirectVarHandle" {
            let target = handle.value("directTarget")?;
            if target.is_null() {
                return Ok(None);
            }
            target
        } else {
            let form = handle.value("vform")?;
            if form.is_null() || form.as_object_ref()?.value("memberName_table")?.is_null() {
                // Unknown indirect handles may bind a different receiver through asDirect().
                // Leave their adapters to the JDK's toMethodHandle implementation.
                return Ok(None);
            }
            var_handle.clone()
        };
        let table = if let Ok(table) = handle.value("methodHandleTable") {
            table
        } else {
            let invokers = handle.value("typesAndInvokers")?;
            if invokers.is_null() {
                return Ok(None);
            }
            invokers.as_object_ref()?.value("methodHandle_table")?
        };
        (table, direct_receiver)
    };
    Ok(array_element_if_non_null(&table, access_mode as usize)?.map(|mh| (mh, direct_receiver)))
}

/// Invoke an access handle for storage types implemented by the JDK.
///
/// On the first access, retain the ordinary `toMethodHandle` path so the JDK
/// resolves the mode and reports unsupported operations. Subsequent accesses
/// reuse its unbound handle and pass the direct receiver explicitly. This avoids
/// allocating a bound adapter and interpreting its `LambdaForm` on every access,
/// while retaining the JDK's casts, bounds, alignment, and memory ordering.
#[async_method]
async fn invoke_via_method_handle<T: Thread + 'static>(
    thread: &Arc<T>,
    all_params: Vec<Value>,
    access_mode: AccessMode,
    access_mode_value: Option<Value>,
) -> Result<Option<Value>> {
    let (var_handle, remaining_args) = all_params.split_first().ok_or_else(|| {
        InternalError("VarHandle fallback requires at least the VarHandle".to_string())
    })?;
    let direct_member = {
        let handle = var_handle.as_object_ref()?;
        if handle.class().name() == "java/lang/invoke/IndirectVarHandle" {
            None
        } else {
            let form = handle.value("vform")?;
            if form.is_null() {
                None
            } else {
                cached_member_name(&form, access_mode)?
            }
        }
    };
    if let Some(member) = direct_member {
        let result =
            super::methodhandle::call_method_handle_target(thread.clone(), &member, all_params)
                .await?;
        return if access_mode.store_ordering().is_some() {
            Ok(None)
        } else {
            Ok(Some(result))
        };
    }
    if let Some((method_handle, direct_receiver)) = cached_access_handle(var_handle, access_mode)? {
        let mut invoke_args = Vec::with_capacity(all_params.len() + 1);
        invoke_args.push(method_handle);
        invoke_args.push(direct_receiver);
        invoke_args.extend_from_slice(remaining_args);
        return super::methodhandle::invoke(thread.clone(), Parameters::new(invoke_args)).await;
    }
    let var_handle = var_handle.clone();
    let remaining_args = remaining_args.to_vec();
    let access_mode_value = match access_mode_value {
        Some(value) => value,
        None => access_mode.java_value(&**thread).await?,
    };

    let mh_result = thread
        .invoke(
            "java/lang/invoke/VarHandle",
            "toMethodHandle(Ljava/lang/invoke/VarHandle$AccessMode;)Ljava/lang/invoke/MethodHandle;",
            &[var_handle, access_mode_value],
        )
        .await?;

    let method_handle = mh_result
        .ok_or_else(|| InternalError("VarHandle.toMethodHandle returned null".to_string()))?;

    let mut invoke_args = vec![method_handle];
    invoke_args.extend(remaining_args);

    let invoke_params = Parameters::new(invoke_args);
    super::methodhandle::invoke(thread.clone(), invoke_params).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.compareAndExchange([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_exchange<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::CompareAndExchange).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.compareAndExchangeAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_exchange_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::CompareAndExchangeAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.compareAndExchangeRelease([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_exchange_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::CompareAndExchangeRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.compareAndSet([Ljava/lang/Object;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn compare_and_set<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::CompareAndSet).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.get([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::Get).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndAdd([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_add<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndAdd).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndAddAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_add_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndAddAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndAddRelease([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_add_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndAddRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseAnd([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_and<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseAnd).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseAndAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_and_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseAndAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseAndRelease([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_and_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseAndRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseOr([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_or<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseOr).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseOrAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_or_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseOrAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseOrRelease([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_or_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseOrRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseXor([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_xor<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseXor).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseXorAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_xor_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseXorAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndBitwiseXorRelease([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_bitwise_xor_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndBitwiseXorRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndSet([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_set<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndSet).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndSetAcquire([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_set_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndSetAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getAndSetRelease([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_and_set_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetAndSetRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getOpaque([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetOpaque).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.getVolatile([Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::GetVolatile).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.set([Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn set<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::Set).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.setOpaque([Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn set_opaque<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::SetOpaque).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.setRelease([Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn set_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::SetRelease).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.setVolatile([Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn set_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::SetVolatile).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.weakCompareAndSet([Ljava/lang/Object;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn weak_compare_and_set<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::WeakCompareAndSet).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.weakCompareAndSetAcquire([Ljava/lang/Object;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn weak_compare_and_set_acquire<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::WeakCompareAndSetAcquire).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.weakCompareAndSetPlain([Ljava/lang/Object;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn weak_compare_and_set_plain<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::WeakCompareAndSetPlain).await
}

#[intrinsic_method(
    "java/lang/invoke/VarHandle.weakCompareAndSetRelease([Ljava/lang/Object;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn weak_compare_and_set_release<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    invoke_var_handle_access_mode(&thread, parameters, AccessMode::WeakCompareAndSetRelease).await
}

#[cfg(test)]
mod tests;
