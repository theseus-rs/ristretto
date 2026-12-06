use crate::bounds;
use crate::java::lang::class::get_class_name;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::{FlatReference, FlatReferenceMut, Value};
use ristretto_macros::async_method;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::{InternalError, PoisonedLock};
use ristretto_types::JavaError::ClassCastException;
use ristretto_types::JavaError::{
    ArrayIndexOutOfBoundsException, ArrayStoreException, NullPointerException,
    WrongMethodTypeException,
};
use ristretto_types::method_resolution::receiver_class;
use ristretto_types::{Assignable, JavaObject, Parameters, Result, Thread, VM};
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
        let target = crate::java::lang::class::get_class_no_init(thread, target).await?;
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
    invocation.call_site_type = Some(collector_type(site).await?);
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

#[async_method]
async fn invoke_var_handle_access_mode<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
    mode: AccessMode,
) -> Result<Option<Value>> {
    let call_site = parameters.call_site_type.take();
    let mut args = parameters.into_vec();
    let original = bounds::index(&args, 0, "VarHandle receiver")?.clone();
    let handle = lazy_initializing_target(&original)?.unwrap_or_else(|| original.clone());
    let storage = classify_var_handle(&handle, mode);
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
        let convertible = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "isConvertibleTo(Ljava/lang/invoke/MethodType;)Z",
                &[target_type.clone(), site.clone()],
            )
            .await?;
        if !convertible.as_bool()? {
            return Err(
                WrongMethodTypeException("Cannot adapt VarHandle access mode type".into()).into(),
            );
        }
        let (sources, site_return) = signature(&site)?;
        let (targets, actual_return) = signature(&target_type)?;
        // The direct JDK entry checks the receiver, index, and values in the order
        // required by the access mode. An asType adapter casts arguments earlier.
        if let Some(member) = &direct_member
            // Plain array assignment casts the value before checking the destination.
            && !matches!((&storage, mode), (Some(VarHandleStorage::Array), AccessMode::Set))
            && let Some(last) = targets.last()
            && wrapper(&get_class_name(&*last.as_object_ref()?)?).is_none()
        {
            let discard = get_class_name(&*site_return.as_object_ref()?)? == "void";
            if (discard || same_erasure(&site_return, &actual_return)?)
                && same_parameter_erasure(&sources, &targets)?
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
        crate::java::lang::class::get_class_no_init(thread, &base).await?
    };
    let (field, storage) = class.static_field_value(field_offset)?;
    Ok(if mode.read_only() {
        Some(
            storage
                .read()
                .map_err(|e| PoisonedLock(e.to_string()))?
                .clone(),
        )
    } else {
        let mut slot = storage.write().map_err(|e| PoisonedLock(e.to_string()))?;
        let (result, new) = mode.update(slot.clone(), operands)?;
        if let Some(value) = new {
            *slot = field.checked_value(value)?;
        }
        result
    })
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
    if let Some(ordering) = mode.load_ordering() {
        return Ok(Some(
            target.as_object_ref()?.value_ordered(offset, ordering)?,
        ));
    }
    if let Some(ordering) = mode.store_ordering() {
        let value = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        target
            .as_object_mut()?
            .set_value_ordered(offset, value.clone(), ordering)?;
        return Ok(None);
    }
    let object = target.as_object_ref()?;
    if mode.is_cas() {
        let expected = bounds::index(operands, 0, "VarHandle expected value")?;
        let replacement = operands
            .last()
            .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
        let (witness, succeeded) =
            object.compare_exchange_slot(offset, expected, replacement.clone())?;
        let result = if mode.returns_witness() {
            witness
        } else {
            Value::from(succeeded)
        };
        return Ok(Some(result));
    }
    let mut current = object.value_ordered(offset, Ordering::SeqCst)?;
    loop {
        let (result, new) = mode.update(current.clone(), operands)?;
        let Some(replacement) = new else {
            return Ok(result);
        };
        let (witness, succeeded) = object.compare_exchange_slot(offset, &current, replacement)?;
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
            let oob_len = {
                let reference = target.as_reference()?;
                let bytes = match &*reference {
                    FlatReference::ByteArray(_) => reference
                        .as_bytes()
                        .ok_or_else(|| InternalError("Expected byte array".into()))?,
                    other => {
                        return Err(ClassCastException {
                            source_class_name: other.class_name()?.replace('/', "."),
                            target_class_name: "[B".to_owned(),
                        }
                        .into());
                    }
                };
                if let Some(idx) = valid_byte_array_view_index(index, bytes.len(), byte_size) {
                    let slice = bounds::range(bytes, idx..idx + byte_size, "byte array view read")?;
                    let value = decode_byte_array_view(kind, big_endian, slice)?;
                    return Ok(Some(value));
                }
                bytes.len()
            };
            Err(byte_array_view_oob_error(thread, index, oob_len, byte_size).await)
        }
        AccessMode::Set => {
            let operand = operands
                .last()
                .ok_or_else(|| InternalError("Missing VarHandle operand".into()))?;
            let oob_len = {
                let mut reference = target.as_reference_mut()?;
                if !matches!(&*reference, FlatReferenceMut::ByteArray(_)) {
                    drop(reference);
                    let source_class_name = target.as_reference()?.class_name()?.replace('/', ".");
                    return Err(ClassCastException {
                        source_class_name,
                        target_class_name: "[B".to_owned(),
                    }
                    .into());
                }
                let bytes = reference
                    .as_bytes_mut()
                    .ok_or_else(|| InternalError("Expected byte array".into()))?;
                if let Some(idx) = valid_byte_array_view_index(index, bytes.len(), byte_size) {
                    let slice =
                        bounds::range_mut(bytes, idx..idx + byte_size, "byte array view write")?;
                    encode_byte_array_view(kind, big_endian, operand, slice)?;
                    return Ok(None);
                }
                bytes.len()
            };
            Err(byte_array_view_oob_error(thread, index, oob_len, byte_size).await)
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

/// Read the unbound access handle cached by the JDK. Java 11/17 keep the table
/// in `TypesAndInvokers`; newer JDKs store it on the `VarHandle` itself.
fn cached_access_handle(var_handle: &Value, access_mode: AccessMode) -> Result<Option<Value>> {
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

/// Invoke an access handle for storage types implemented by the JDK.
///
/// On the first access, retain the ordinary `toMethodHandle` path so the JDK
/// resolves the mode and reports unsupported operations. Subsequent accesses
/// reuse its unbound handle and pass the receiver explicitly. This avoids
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
    if let Some(method_handle) = cached_access_handle(var_handle, access_mode)? {
        let mut invoke_args = Vec::with_capacity(all_params.len() + 1);
        invoke_args.push(method_handle);
        invoke_args.extend_from_slice(&all_params);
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
mod tests {
    use super::*;

    #[tokio::test]
    async fn widening_float_return_does_not_allocate_java_objects() -> Result<()> {
        use ristretto_types::JavaObject;

        let (vm, thread) = crate::test::thread().await?;
        let source = thread.class("float").await?.to_object(&thread).await?;
        let target = thread.class("double").await?.to_object(&thread).await?;
        let collector = vm.garbage_collector();
        let before = collector.statistics()?.bytes_live;
        for n in [-0.0f32, 1.25, f32::MAX, f32::MIN_POSITIVE] {
            let value = adapt_value(&*thread, &source, &target, Some(Value::Float(n)))
                .await?
                .expect("double");
            assert_eq!(value.as_f64()?.to_bits(), f64::from(n).to_bits());
        }
        assert_eq!(collector.statistics()?.bytes_live, before);
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_field_instance_updates_by_offset() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let target = thread
            .object("java/lang/Integer", "I", &[Value::Int(10)])
            .await?;
        let class = thread.class("java/lang/Integer").await?;
        let offset = class.object_field_offset("value")?;

        let result = dispatch_field_instance(
            AccessMode::GetAndSet,
            offset,
            &[target.clone(), Value::Int(12)],
        )?;
        assert_eq!(Some(Value::Int(10)), result);
        let result = dispatch_field_instance(
            AccessMode::GetAndAdd,
            offset,
            &[target.clone(), Value::Int(3)],
        )?;
        assert_eq!(Some(Value::Int(12)), result);
        let result = dispatch_field_instance(
            AccessMode::GetAndBitwiseAnd,
            offset,
            &[target.clone(), Value::Int(7)],
        )?;
        assert_eq!(Some(Value::Int(15)), result);
        let result = dispatch_field_instance(
            AccessMode::GetAndBitwiseXor,
            offset,
            &[target.clone(), Value::Int(2)],
        )?;
        assert_eq!(Some(Value::Int(7)), result);
        assert_eq!(Value::Int(5), target.as_object_ref()?.value(offset)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_byte_array_view_subword() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let buffer = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

        // Short (BE & LE, including negative sign-extension)
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Short,
            true,
            &[buffer.clone(), Value::Int(1), Value::Int(-0x1234)],
        )
        .await?;
        assert_eq!(
            Some(Value::Int(-0x1234)),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Short,
                true,
                &[buffer.clone(), Value::Int(1)],
            )
            .await?
        );
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Short,
            false,
            &[buffer.clone(), Value::Int(3), Value::Int(0x1234)],
        )
        .await?;
        assert_eq!(
            Some(Value::Int(0x1234)),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Short,
                false,
                &[buffer.clone(), Value::Int(3)],
            )
            .await?
        );

        // Char (zero-extended >= 0x8000)
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Char,
            true,
            &[buffer.clone(), Value::Int(1), Value::Int(0x89AB)],
        )
        .await?;
        assert_eq!(
            Some(Value::Int(0x89AB)),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Char,
                true,
                &[buffer, Value::Int(1)],
            )
            .await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_byte_array_view_int_long() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let buffer = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

        // Int (BE & LE)
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Int,
            true,
            &[buffer.clone(), Value::Int(1), Value::Int(0x1234_5678)],
        )
        .await?;
        assert_eq!(
            Some(Value::Int(0x1234_5678)),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Int,
                true,
                &[buffer.clone(), Value::Int(1)],
            )
            .await?
        );
        assert_eq!(
            Some(Value::Int(0x7856_3412)),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Int,
                false,
                &[buffer.clone(), Value::Int(1)],
            )
            .await?
        );

        // Long (BE & LE)
        let sample_long = 0x0123_4567_89AB_CDEFu64.cast_signed();
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Long,
            true,
            &[buffer.clone(), Value::Int(3), Value::Long(sample_long)],
        )
        .await?;
        assert_eq!(
            Some(Value::Long(sample_long)),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Long,
                true,
                &[buffer.clone(), Value::Int(3)],
            )
            .await?
        );
        assert_eq!(
            Some(Value::Long(sample_long.swap_bytes())),
            dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Long,
                false,
                &[buffer, Value::Int(3)],
            )
            .await?
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_byte_array_view_floats() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let buffer = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));

        // Float (raw NaN bits preserved)
        let nan_float = f32::from_bits(0x7FC0_1234);
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Float,
            true,
            &[buffer.clone(), Value::Int(5), Value::Float(nan_float)],
        )
        .await?;
        let read_float = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Float,
            true,
            &[buffer.clone(), Value::Int(5)],
        )
        .await?
        .expect("float");
        assert_eq!(read_float.as_f32()?.to_bits(), nan_float.to_bits());

        // Double (raw NaN bits preserved, LE)
        let nan_double = f64::from_bits(0x7FF8_0000_0000_5678);
        dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Double,
            false,
            &[buffer.clone(), Value::Int(7), Value::Double(nan_double)],
        )
        .await?;
        let read_double = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Double,
            false,
            &[buffer, Value::Int(7)],
        )
        .await?
        .expect("double");
        assert_eq!(read_double.as_f64()?.to_bits(), nan_double.to_bits());

        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_byte_array_view_type_errors() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Null target -> NullPointerException
        let result = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Long,
            true,
            &[Value::Object(None), Value::Int(0)],
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));

        // Non-byte[] target -> ClassCastException
        let int_array = Value::new_object(gc, Reference::IntArray(vec![0; 4]));
        let result = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Int,
            true,
            &[int_array.clone(), Value::Int(0)],
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(ClassCastException { .. }))
        ));
        let result = dispatch_byte_array_view(
            &thread,
            AccessMode::Set,
            ByteArrayViewKind::Int,
            true,
            &[int_array, Value::Int(0), Value::Int(1)],
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(ClassCastException { .. }))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_dispatch_byte_array_view_oob_errors() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Out-of-bounds / negative / array shorter than element size (OpenJDK reports negative bound)
        let short_buf = Value::new_object(gc, Reference::ByteArray(vec![0i8; 4]));
        for bad_index in [-1, 0, 1] {
            let err = dispatch_byte_array_view(
                &thread,
                AccessMode::Get,
                ByteArrayViewKind::Long,
                true,
                &[short_buf.clone(), Value::Int(bad_index)],
            )
            .await
            .expect_err("expected ArrayIndexOutOfBoundsException");
            let ristretto_types::Error::Throwable(throwable) = err else {
                panic!("expected Java Throwable, got {err:?}");
            };
            assert_eq!(
                throwable.as_object_ref()?.class().name(),
                "java/lang/ArrayIndexOutOfBoundsException"
            );
            let message = thread
                .try_invoke(
                    "java/lang/Throwable",
                    "getMessage()Ljava/lang/String;",
                    &[throwable],
                )
                .await?
                .as_string()?;
            assert_eq!(
                message,
                format!("Index {bad_index} out of bounds for length -3")
            );
        }
        let result = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Int,
            true,
            &[short_buf, Value::Int(1)],
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException {
                    index: 1,
                    length: 1
                }
            ))
        ));
        let eight_buf = Value::new_object(gc, Reference::ByteArray(vec![0i8; 8]));
        let result = dispatch_byte_array_view(
            &thread,
            AccessMode::Get,
            ByteArrayViewKind::Int,
            true,
            &[eight_buf, Value::Int(5)],
        )
        .await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                ArrayIndexOutOfBoundsException {
                    index: 5,
                    length: 5
                }
            ))
        ));

        Ok(())
    }

    #[tokio::test]
    async fn test_byte_array_view_varhandle_caches_access_mode_type() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let long_array_class = thread.class("[J").await?.to_object(&thread).await?;
        let byte_order_class = thread.class("java/nio/ByteOrder").await?;
        let big_endian = byte_order_class.static_value("BIG_ENDIAN")?;

        let vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
                &[long_array_class, big_endian],
            )
            .await?;

        assert!(matches!(
            classify_var_handle(&vh, AccessMode::Get),
            Some(VarHandleStorage::ByteArrayView {
                kind: ByteArrayViewKind::Long,
                big_endian: true
            })
        ));
        assert!(classify_var_handle(&vh, AccessMode::GetVolatile).is_none());

        let gc = vm.garbage_collector();
        let bytes = Value::new_object(gc, Reference::ByteArray(vec![0i8; 16]));
        let sample = 0x1122_3344_5566_7788i64;

        set(
            thread.clone(),
            Parameters::new(vec![
                vh.clone(),
                bytes.clone(),
                Value::Int(2),
                Value::Long(sample),
            ]),
        )
        .await?;
        assert!(cached_access_mode_type(&vh, AccessMode::Set)?.is_some());

        let first = get(
            thread.clone(),
            Parameters::new(vec![vh.clone(), bytes.clone(), Value::Int(2)]),
        )
        .await?;
        assert_eq!(Some(Value::Long(sample)), first);
        assert!(cached_access_mode_type(&vh, AccessMode::Get)?.is_some());

        // Second call uses the cached accessModeType
        let second = get(thread, Parameters::new(vec![vh, bytes, Value::Int(2)])).await?;
        assert_eq!(Some(Value::Long(sample)), second);

        Ok(())
    }

    #[tokio::test]
    async fn test_byte_array_view_varhandle_java11_cache_and_oob() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::java11_thread().await?;
        let int_array_class = thread.class("[I").await?.to_object(&thread).await?;
        let byte_order_class = thread.class("java/nio/ByteOrder").await?;
        let big_endian = byte_order_class.static_value("BIG_ENDIAN")?;

        let vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
                &[int_array_class, big_endian],
            )
            .await?;

        let gc = vm.garbage_collector();
        let bytes = Value::new_object(gc, Reference::ByteArray(vec![0i8; 8]));

        set(
            thread.clone(),
            Parameters::new(vec![
                vh.clone(),
                bytes.clone(),
                Value::Int(1),
                Value::Int(0x1234_5678),
            ]),
        )
        .await?;
        // Java 11 caches MethodTypes in typesAndInvokers.methodType_table
        assert!(cached_access_mode_type(&vh, AccessMode::Set)?.is_some());

        let loaded = get(
            thread.clone(),
            Parameters::new(vec![vh.clone(), bytes.clone(), Value::Int(1)]),
        )
        .await?;
        assert_eq!(Some(Value::Int(0x1234_5678)), loaded);
        assert!(cached_access_mode_type(&vh, AccessMode::Get)?.is_some());

        // JDK 11 throws IndexOutOfBoundsException (not ArrayIndexOutOfBoundsException) with valid length 5
        let err = get(
            thread.clone(),
            Parameters::new(vec![vh.clone(), bytes.clone(), Value::Int(5)]),
        )
        .await
        .expect_err("expected IndexOutOfBoundsException on JDK 11");
        let ristretto_types::Error::Throwable(throwable) = err else {
            panic!("expected Java Throwable, got {err:?}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/IndexOutOfBoundsException"
        );
        let message = thread
            .try_invoke(
                "java/lang/Throwable",
                "getMessage()Ljava/lang/String;",
                &[throwable],
            )
            .await?
            .as_string()?;
        assert_eq!(message, "Index 5 out of bounds for length 5");

        // Same for Set OOB on JDK 11
        let set_err = set(
            thread,
            Parameters::new(vec![vh, bytes, Value::Int(5), Value::Int(1)]),
        )
        .await
        .expect_err("expected IndexOutOfBoundsException on JDK 11 set");
        let ristretto_types::Error::Throwable(set_throwable) = set_err else {
            panic!("expected Java Throwable, got {set_err:?}");
        };
        assert_eq!(
            set_throwable.as_object_ref()?.class().name(),
            "java/lang/IndexOutOfBoundsException"
        );

        Ok(())
    }

    #[tokio::test]
    async fn test_cached_member_name_and_final_field_rejection() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let int_array_class = thread.class("[I").await?.to_object(&thread).await?;
        let array_vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "arrayElementVarHandle(Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
                &[int_array_class],
            )
            .await?;

        let array = Value::new_object(vm.garbage_collector(), Reference::IntArray(vec![0; 4]));
        set(
            thread.clone(),
            Parameters::new(vec![
                array_vh.clone(),
                array.clone(),
                Value::Int(2),
                Value::Int(99),
            ]),
        )
        .await?;
        let vform = array_vh.as_object_ref()?.value("vform")?;
        assert!(cached_member_name(&vform, AccessMode::Set)?.is_some());

        // Second set reuses cached MemberName and updates value cleanly
        set(
            thread.clone(),
            Parameters::new(vec![
                array_vh.clone(),
                array.clone(),
                Value::Int(2),
                Value::Int(100),
            ]),
        )
        .await?;
        assert_eq!(
            Some(Value::Int(100)),
            get(
                thread.clone(),
                Parameters::new(vec![array_vh, array, Value::Int(2)]),
            )
            .await?
        );

        // Final static field must still throw UnsupportedOperationException on set
        let lookup = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "publicLookup()Ljava/lang/invoke/MethodHandles$Lookup;",
                &[] as &[Value],
            )
            .await?;
        let string_class = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let field_name = "CASE_INSENSITIVE_ORDER".to_object(&thread).await?;
        let comparator_class = thread
            .class("java/util/Comparator")
            .await?
            .to_object(&thread)
            .await?;
        let final_vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles$Lookup",
                "findStaticVarHandle(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/invoke/VarHandle;",
                &[lookup, string_class, field_name, comparator_class],
            )
            .await?;

        let err = set(thread, Parameters::new(vec![final_vh, Value::Object(None)]))
            .await
            .expect_err("expected UnsupportedOperationException for final field set");
        let ristretto_types::Error::Throwable(throwable) = err else {
            panic!("expected Java Throwable, got {err:?}");
        };
        assert_eq!(
            throwable.as_object_ref()?.class().name(),
            "java/lang/UnsupportedOperationException"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_byte_array_view_exact_and_adapted_call_site() -> Result<()> {
        use ristretto_classloader::Reference;

        let (vm, thread) = crate::test::thread().await?;
        let long_array_class = thread.class("[J").await?.to_object(&thread).await?;
        let byte_order_class = thread.class("java/nio/ByteOrder").await?;
        let big_endian = byte_order_class.static_value("BIG_ENDIAN")?;

        let vh = thread
            .try_invoke(
                "java/lang/invoke/MethodHandles",
                "byteArrayViewVarHandle(Ljava/lang/Class;Ljava/nio/ByteOrder;)Ljava/lang/invoke/VarHandle;",
                &[long_array_class, big_endian],
            )
            .await?;
        let exact_vh = thread
            .try_invoke(
                "java/lang/invoke/VarHandle",
                "withInvokeExactBehavior()Ljava/lang/invoke/VarHandle;",
                std::slice::from_ref(&vh),
            )
            .await?;

        // Build call-site MethodType (Object, int)long — mismatched vs exact (byte[], int)long
        let long_class = thread.class("long").await?.to_object(&thread).await?;
        let object_class = thread
            .class("java/lang/Object")
            .await?
            .to_object(&thread)
            .await?;
        let int_class = thread.class("int").await?.to_object(&thread).await?;
        let class_array_class = thread.class("[Ljava/lang/Class;").await?;
        let ptypes = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((class_array_class, vec![object_class, int_class]))?,
        );
        let adapted_site = thread
            .try_invoke(
                "java/lang/invoke/MethodType",
                "methodType(Ljava/lang/Class;[Ljava/lang/Class;)Ljava/lang/invoke/MethodType;",
                &[long_class, ptypes],
            )
            .await?;

        let bytes = Value::new_object(vm.garbage_collector(), Reference::ByteArray(vec![0i8; 16]));
        let sample = 0x0F1E_2D3C_4B5A_6978i64;
        set(
            thread.clone(),
            Parameters::new(vec![
                vh.clone(),
                bytes.clone(),
                Value::Int(3),
                Value::Long(sample),
            ]),
        )
        .await?;

        // Exact VarHandle rejects mismatched call-site type
        let mut exact_params = Parameters::new(vec![exact_vh, bytes.clone(), Value::Int(3)]);
        exact_params.call_site_type = Some(adapted_site.clone());
        let exact_err = get(thread.clone(), exact_params).await;
        assert!(matches!(
            exact_err,
            Err(ristretto_types::Error::JavaError(WrongMethodTypeException(
                _
            )))
        ));

        // Non-exact VarHandle adapts (Object, int)long to (byte[], int)long and reads via fast path
        let mut adapted_params = Parameters::new(vec![vh, bytes, Value::Int(3)]);
        adapted_params.call_site_type = Some(adapted_site);
        let adapted_value = get(thread, adapted_params).await?;
        assert_eq!(Some(Value::Long(sample)), adapted_value);
        Ok(())
    }

    #[tokio::test]
    async fn test_compare_and_exchange_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = compare_and_exchange(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_compare_and_exchange_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = compare_and_exchange_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_compare_and_exchange_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = compare_and_exchange_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_compare_and_set_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = compare_and_set(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get(thread, Parameters::default()).await;
        // With no arguments, get should return an error
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_add_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_add(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_add_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_add_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_add_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_add_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_and_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_and(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_and_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_and_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_and_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_and_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_or_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_or(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_or_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_or_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_or_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_or_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_xor_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_xor(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_xor_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_xor_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_bitwise_xor_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_bitwise_xor_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_set_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_set(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_set_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_set_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_and_set_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_and_set_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_opaque_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_opaque(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_get_volatile_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_volatile(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_opaque_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_opaque(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_set_volatile_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_volatile(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_weak_compare_and_set_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = weak_compare_and_set(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_weak_compare_and_set_acquire_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = weak_compare_and_set_acquire(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_weak_compare_and_set_plain_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = weak_compare_and_set_plain(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_weak_compare_and_set_release_requires_varhandle() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = weak_compare_and_set_release(thread, Parameters::default()).await;
        assert!(result.is_err());
    }
}
