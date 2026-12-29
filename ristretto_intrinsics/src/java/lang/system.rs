#[cfg(test)]
use crate::bounds;
use crate::java::lang::object::hash_code;
use crate::properties;
use ristretto_classfile::VersionSpecification::{Any, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, Class, FlatReference, GcObject, Value};
#[cfg(test)]
use ristretto_gc::Gc;
#[cfg(test)]
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
#[cfg(test)]
use ristretto_types::JavaError::IllegalArgumentException;
use ristretto_types::JavaError::{
    ArrayIndexOutOfBoundsException, ArrayStoreException, NullPointerException,
};
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::env::consts::OS;
#[cfg(test)]
use std::fmt::Debug;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(test)]
fn arraycopy_vec<T: Clone + Debug + PartialEq + Send + Sync>(
    source: &Gc<RwLock<Vec<T>>>,
    source_position: usize,
    destination: &Gc<RwLock<Vec<T>>>,
    destination_position: usize,
    length: usize,
) -> Result<()> {
    if Gc::ptr_eq(source, destination) {
        let mut array = source.write();
        arraycopy_within_helper(&mut array, source_position, destination_position, length)
    } else {
        let source = source.read();
        let mut destination = destination.write();
        arraycopy_helper(
            &source,
            source_position,
            &mut destination,
            destination_position,
            length,
        )
    }
}

#[cfg(test)]
fn arraycopy_helper<T: Clone>(
    source: &[T],
    source_position: usize,
    destination: &mut [T],
    destination_position: usize,
    length: usize,
) -> Result<()> {
    let source_end = source_position
        .checked_add(length)
        .ok_or_else(|| IllegalArgumentException("source array index out of bounds".to_string()))?;
    let destination_end = destination_position.checked_add(length).ok_or_else(|| {
        IllegalArgumentException("destination array index out of bounds".to_string())
    })?;
    if source_end > source.len() {
        return Err(
            IllegalArgumentException("source array index out of bounds".to_string()).into(),
        );
    }
    if destination_end > destination.len() {
        return Err(
            IllegalArgumentException("destination array index out of bounds".to_string()).into(),
        );
    }
    let source = bounds::range(
        source,
        source_position..source_end,
        "System.arraycopy source",
    )?;
    let destination = bounds::range_mut(
        destination,
        destination_position..destination_end,
        "System.arraycopy destination",
    )?;
    destination.clone_from_slice(source);
    Ok(())
}

#[cfg(test)]
fn arraycopy_within_helper<T: Clone>(
    array: &mut [T],
    source_position: usize,
    destination_position: usize,
    length: usize,
) -> Result<()> {
    let source_end = source_position
        .checked_add(length)
        .ok_or_else(|| IllegalArgumentException("source array index out of bounds".to_string()))?;
    let destination_end = destination_position.checked_add(length).ok_or_else(|| {
        IllegalArgumentException("destination array index out of bounds".to_string())
    })?;
    if source_end > array.len() {
        return Err(
            IllegalArgumentException("source array index out of bounds".to_string()).into(),
        );
    }
    if destination_end > array.len() {
        return Err(
            IllegalArgumentException("destination array index out of bounds".to_string()).into(),
        );
    }
    let temp = bounds::range(
        array,
        source_position..source_end,
        "System.arraycopy source",
    )?
    .to_vec();
    let destination = bounds::range_mut(
        array,
        destination_position..destination_end,
        "System.arraycopy destination",
    )?;
    destination.clone_from_slice(&temp);
    Ok(())
}

fn check_arraycopy_bounds(
    source_position_i32: i32,
    src_len: usize,
    destination_position_i32: i32,
    dst_len: usize,
    length_i32: i32,
) -> Result<(usize, usize, usize)> {
    let Ok(source_position) = usize::try_from(source_position_i32) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: source_position_i32,
            length: src_len,
        }
        .into());
    };
    let Ok(destination_position) = usize::try_from(destination_position_i32) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: destination_position_i32,
            length: dst_len,
        }
        .into());
    };
    let Ok(length) = usize::try_from(length_i32) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: length_i32,
            length: src_len,
        }
        .into());
    };
    let Some(source_end) = source_position.checked_add(length) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: source_position_i32.saturating_add(length_i32),
            length: src_len,
        }
        .into());
    };
    if source_end > src_len {
        return Err(ArrayIndexOutOfBoundsException {
            index: source_position_i32.saturating_add(length_i32),
            length: src_len,
        }
        .into());
    }
    let Some(destination_end) = destination_position.checked_add(length) else {
        return Err(ArrayIndexOutOfBoundsException {
            index: destination_position_i32.saturating_add(length_i32),
            length: dst_len,
        }
        .into());
    };
    if destination_end > dst_len {
        return Err(ArrayIndexOutOfBoundsException {
            index: destination_position_i32.saturating_add(length_i32),
            length: dst_len,
        }
        .into());
    }
    Ok((source_position, destination_position, length))
}

fn is_class_assignable_sync(target: &Arc<Class>, source: &Arc<Class>) -> Result<bool> {
    if Arc::ptr_eq(target, source) || target.name() == "java/lang/Object" {
        return Ok(true);
    }
    if let Some(parent) = source.parent()?
        && is_class_assignable_sync(target, &parent)?
    {
        return Ok(true);
    }
    for interface in source.interfaces()? {
        if is_class_assignable_sync(target, &interface)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_ref_array_assignable_sync(dst_class: &Arc<Class>, src_class: &Arc<Class>) -> Result<bool> {
    if Arc::ptr_eq(dst_class, src_class) || dst_class.name() == "[Ljava/lang/Object;" {
        return Ok(true);
    }
    let dst_dims = dst_class.array_dimensions();
    let src_dims = src_class.array_dimensions();
    if dst_dims == src_dims {
        let dst_is_prim = !dst_class.name().ends_with(';');
        let src_is_prim = !src_class.name().ends_with(';');
        if dst_is_prim && src_is_prim {
            return Ok(dst_class.name() == src_class.name());
        }
        if dst_is_prim != src_is_prim {
            return Ok(false);
        }
        let (Some(dst_base), Some(src_base)) =
            (dst_class.array_base_class(), src_class.array_base_class())
        else {
            return Ok(false);
        };
        if !src_base.is_linked() && !Arc::ptr_eq(dst_base, src_base) {
            return Ok(false);
        }
        return is_class_assignable_sync(dst_base, src_base);
    }
    if dst_dims < src_dims {
        return Ok(matches!(
            dst_class.array_base_element_type(),
            "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
        ));
    }
    Ok(false)
}

fn is_element_assignable_to_component(dst_class: &Arc<Class>, elem: &GcObject) -> Result<bool> {
    let dst_dims = dst_class.array_dimensions();
    let comp_dims = dst_dims.saturating_sub(1);
    let dst_base_name = dst_class.array_base_element_type();
    if let Ok(elem_class) = elem.object_class() {
        if elem_class.is_array() {
            let elem_dims = elem_class.array_dimensions();
            if comp_dims == 0 {
                return Ok(matches!(
                    dst_base_name,
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                ));
            }
            if comp_dims == elem_dims {
                let dst_is_prim = !dst_class.name().ends_with(';');
                let elem_is_prim = !elem_class.name().ends_with(';');
                if dst_is_prim && elem_is_prim {
                    return Ok(dst_class.name().strip_prefix('[') == Some(elem_class.name()));
                }
                if dst_is_prim != elem_is_prim {
                    return Ok(false);
                }
                let (Some(dst_base), Some(elem_base)) =
                    (dst_class.array_base_class(), elem_class.array_base_class())
                else {
                    return Ok(false);
                };
                return is_class_assignable_sync(dst_base, elem_base);
            }
            if comp_dims < elem_dims {
                return Ok(matches!(
                    dst_base_name,
                    "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
                ));
            }
            return Ok(false);
        }
        if comp_dims > 0 {
            return Ok(false);
        }
        if dst_base_name == "java/lang/Object" {
            return Ok(true);
        }
        let Some(dst_base) = dst_class.array_base_class() else {
            return Ok(false);
        };
        return is_class_assignable_sync(dst_base, &elem_class);
    }

    // Primitive array element (`[Z`, `[B`, `[C`, `[S`, `[I`, `[J`, `[F`, `[D`).
    if comp_dims == 0 {
        return Ok(matches!(
            dst_base_name,
            "java/lang/Object" | "java/lang/Cloneable" | "java/io/Serializable"
        ));
    }
    if comp_dims == 1 {
        let elem_name = elem.class_name()?;
        return Ok(dst_class.name().strip_prefix('[') == Some(elem_name.as_str()));
    }
    Ok(false)
}

/// Zero-refcount fast path for `System.arraycopy`.
///
/// Covers null checks, matching primitive arrays, and guaranteed-compatible reference arrays
/// (identical array type or destination `[Ljava/lang/Object;`). Narrowing reference array copies
/// and non-array `ArrayStoreException` diagnostics delegate to `arraycopy`.
///
/// # Errors
/// Returns `NullPointerException`, `ArrayStoreException`, or `ArrayIndexOutOfBoundsException`
/// per the Java SE specification.
pub fn arraycopy_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [
        BorrowedValue::Object(source_opt),
        BorrowedValue::Int(source_position_i32),
        BorrowedValue::Object(destination_opt),
        BorrowedValue::Int(destination_position_i32),
        BorrowedValue::Int(length_i32),
    ] = *args
    else {
        return Ok(None);
    };

    let Some(source) = source_opt else {
        return Err(
            NullPointerException(Some("arraycopy: source array is null".to_string())).into(),
        );
    };
    let Some(destination) = destination_opt else {
        return Err(
            NullPointerException(Some("arraycopy: destination array is null".to_string())).into(),
        );
    };

    let src_type = source.type_id();
    let dst_type = destination.type_id();
    if src_type <= ristretto_gc::TYPE_ID_DOUBLE_ARRAY
        && dst_type <= ristretto_gc::TYPE_ID_DOUBLE_ARRAY
    {
        if src_type != dst_type {
            return Err(ArrayStoreException(
                "arraycopy: primitive array component types must match".to_string(),
            )
            .into());
        }
        let (source_position, destination_position, length) = check_arraycopy_bounds(
            source_position_i32,
            source.array_length(),
            destination_position_i32,
            destination.array_length(),
            length_i32,
        )?;
        if length > 0 {
            source
                .arraycopy_to(source_position, destination, destination_position, length)
                .map_err(|err| InternalError(err.to_string()))?;
        }
        return Ok(Some(BorrowedReturn::Void));
    }

    if src_type > ristretto_gc::TYPE_ID_DOUBLE_ARRAY
        && dst_type > ristretto_gc::TYPE_ID_DOUBLE_ARRAY
        && source.is_reference_array()
        && destination.is_reference_array()
        && (source.ptr_eq(destination)
            || src_type == dst_type
            || destination.is_object_array_class())
    {
        let (source_position, destination_position, length) = check_arraycopy_bounds(
            source_position_i32,
            source.array_length(),
            destination_position_i32,
            destination.array_length(),
            length_i32,
        )?;
        if length > 0 {
            source
                .arraycopy_to(source_position, destination, destination_position, length)
                .map_err(|err| InternalError(err.to_string()))?;
        }
        return Ok(Some(BorrowedReturn::Void));
    }

    Ok(None)
}

#[intrinsic_method(
    "java/lang/System.arraycopy(Ljava/lang/Object;ILjava/lang/Object;II)V",
    Any,
    fast_sync = arraycopy_fast
)]
#[expect(clippy::too_many_lines)]
pub fn arraycopy<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let length_i32 = parameters.pop_int()?;
    let destination_position_i32 = parameters.pop_int()?;
    let destination_opt = parameters.pop_reference()?;
    let source_position_i32 = parameters.pop_int()?;
    let source_opt = parameters.pop_reference()?;

    // 1. Null check (per Java SE spec, NullPointerException takes precedence).
    let Some(source) = source_opt else {
        return Err(
            NullPointerException(Some("arraycopy: source array is null".to_string())).into(),
        );
    };
    let Some(destination) = destination_opt else {
        return Err(
            NullPointerException(Some("arraycopy: destination array is null".to_string())).into(),
        );
    };

    // 2. Sync zero-overhead primitive array fast path (no TypeTable lookup or FlatReference wrapping).
    let src_type = source.type_id();
    let dst_type = destination.type_id();
    if src_type <= ristretto_gc::TYPE_ID_DOUBLE_ARRAY
        && dst_type <= ristretto_gc::TYPE_ID_DOUBLE_ARRAY
    {
        if src_type != dst_type {
            return Err(ArrayStoreException(
                "arraycopy: primitive array component types must match".to_string(),
            )
            .into());
        }
        let (source_position, destination_position, length) = check_arraycopy_bounds(
            source_position_i32,
            source.array_length(),
            destination_position_i32,
            destination.array_length(),
            length_i32,
        )?;
        if length > 0 {
            source
                .arraycopy_to(source_position, &destination, destination_position, length)
                .map_err(|err| InternalError(err.to_string()))?;
        }
        return Ok(None);
    }

    // 2b. Sync same-type reference array fast path (avoids cloning `Arc<Class>` on identical types).
    if src_type == dst_type && source.is_reference_array() {
        let (source_position, destination_position, length) = check_arraycopy_bounds(
            source_position_i32,
            source.array_length(),
            destination_position_i32,
            destination.array_length(),
            length_i32,
        )?;
        if length > 0 {
            source
                .arraycopy_to(source_position, &destination, destination_position, length)
                .map_err(|err| InternalError(err.to_string()))?;
        }
        return Ok(None);
    }

    // 3. ArrayStoreException checks for non-arrays or primitive/reference mismatches (before bounds).
    let (src_len, dst_len, ref_copy) = {
        let src_ref = source.as_reference()?;
        let dst_ref = destination.as_reference()?;
        match (&src_ref, &dst_ref) {
            (FlatReference::Array(src), FlatReference::Array(dst)) => {
                let classes = if source.ptr_eq(&destination)
                    || dst.class.name() == "[Ljava/lang/Object;"
                    || Arc::ptr_eq(&src.class, &dst.class)
                {
                    None
                } else {
                    Some((src.class.clone(), dst.class.clone()))
                };
                (src.len(), dst.len(), classes)
            }
            (FlatReference::Object(_), _) | (_, FlatReference::Object(_)) => {
                return Err(ArrayStoreException(
                    "arraycopy: source and destination must be arrays".to_string(),
                )
                .into());
            }
            _ => {
                return Err(ArrayStoreException(
                    "arraycopy: source and destination must be arrays of compatible types"
                        .to_string(),
                )
                .into());
            }
        }
    };

    // 4. Bounds check (ArrayIndexOutOfBoundsException).
    let (source_position, destination_position, length) = check_arraycopy_bounds(
        source_position_i32,
        src_len,
        destination_position_i32,
        dst_len,
        length_i32,
    )?;
    if length == 0 {
        return Ok(None);
    }

    // 5. Reference array narrowing copy (copies valid prefix before throwing ArrayStoreException).
    if let Some((src_class, dst_class)) = ref_copy
        && !is_ref_array_assignable_sync(&dst_class, &src_class)?
    {
        let mut valid_count = 0usize;
        let mut store_error: Option<String> = None;
        for i in 0..length {
            let elem = source
                .as_ref_array()?
                .get(source_position + i)
                .unwrap_or_else(Value::null);
            if let Value::Object(Some(obj_ref)) = elem
                && !is_element_assignable_to_component(&dst_class, &obj_ref)?
            {
                let elem_name = obj_ref
                    .class_name()
                    .unwrap_or_else(|_| "<unknown>".to_string())
                    .replace('/', ".");
                store_error = Some(elem_name);
                break;
            }
            valid_count += 1;
        }
        if valid_count > 0 {
            source
                .arraycopy_to(
                    source_position,
                    &destination,
                    destination_position,
                    valid_count,
                )
                .map_err(|err| InternalError(err.to_string()))?;
        }
        if let Some(elem_name) = store_error {
            return Err(ArrayStoreException(format!(
                "arraycopy: element type mismatch: can not cast {elem_name} to component type of {}",
                dst_class.name()
            ))
            .into());
        }
        return Ok(None);
    }

    source
        .arraycopy_to(source_position, &destination, destination_position, length)
        .map_err(|err| InternalError(err.to_string()))?;

    Ok(None)
}

/// Zero-refcount fast path for `java/lang/System.currentTimeMillis()J`.
///
/// # Errors
/// Returns an error if the system clock precedes `UNIX_EPOCH`.
pub fn current_time_millis_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    if !args.is_empty() {
        return Ok(None);
    }
    let now = SystemTime::now();
    let duration = now
        .duration_since(UNIX_EPOCH)
        .map_err(|error| InternalError(error.to_string()))?;
    let time = i64::try_from(duration.as_millis())?;
    Ok(Some(BorrowedReturn::Long(time)))
}

#[intrinsic_method(
    "java/lang/System.currentTimeMillis()J",
    Any,
    fast_sync = current_time_millis_fast
)]
pub fn current_time_millis<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let now = SystemTime::now();
    let duration = now
        .duration_since(UNIX_EPOCH)
        .map_err(|error| InternalError(error.to_string()))?;
    let time = i64::try_from(duration.as_millis())?;
    Ok(Some(Value::Long(time)))
}

/// Zero-refcount fast path for `java/lang/System.identityHashCode(Ljava/lang/Object;)I`.
///
/// # Errors
/// Never returns an error; delegates malformed argument lists to `identity_hash_code`.
pub fn identity_hash_code_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    match args {
        [BorrowedValue::Object(None)] => Ok(Some(BorrowedReturn::Int(0))),
        [BorrowedValue::Object(Some(_))] => crate::java::lang::object::hash_code_fast(thread, args),
        _ => Ok(None),
    }
}

#[intrinsic_method(
    "java/lang/System.identityHashCode(Ljava/lang/Object;)I",
    Any,
    fast_sync = identity_hash_code_fast
)]
pub fn identity_hash_code<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    if value.is_null() {
        return Ok(Some(Value::Int(0)));
    }
    parameters.push(value);
    hash_code(thread, parameters)
}

#[intrinsic_method(
    "java/lang/System.initProperties(Ljava/util/Properties;)Ljava/util/Properties;",
    LessThanOrEqual(JAVA_11)
)]
/// Mechanism for initializing properties for Java versions <= 11
pub async fn init_properties<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let properties = parameters.pop()?;
    let properties_class = thread.class("java.util.Properties").await?;
    let set_property_method = properties_class.resolve_method(
        "setProperty",
        "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/Object;",
    )?;
    let receiver_class = properties.as_object_ref()?.class().clone();
    let set_property_method = receiver_class.select_concrete_method(&set_property_method)?;
    let system_properties = &mut properties::system(&thread).await?;

    for (key, value) in system_properties.iter() {
        let key = key.to_object(&thread).await?;
        let value = value.clone();
        let parameters = vec![properties.clone(), key, value];
        thread
            .execute(
                &set_property_method.declaring_class,
                &set_property_method.method,
                &parameters,
            )
            .await?;
    }
    // Configuration properties model command-line -D options. Install them after the platform
    // defaults so they are visible through System.getProperty and override default values, as they
    // do in HotSpot. Java 17+ receives these through SystemProps$Raw.vmProperties instead.
    for (key, value) in thread.vm()?.system_properties() {
        let key = key.to_object(&thread).await?;
        let value = value.to_object(&thread).await?;
        let parameters = vec![properties.clone(), key, value];
        thread
            .execute(
                &set_property_method.declaring_class,
                &set_property_method.method,
                &parameters,
            )
            .await?;
    }
    Ok(Some(properties))
}

#[intrinsic_method(
    "java/lang/System.mapLibraryName(Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn map_library_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let object = parameters.pop()?;
    let library_name = object.as_string()?;
    let library_file_name = match OS {
        "macos" => ["lib", &library_name, ".dylib"].concat(),
        "windows" => [&library_name, ".dll"].concat(),
        _ => ["lib", &library_name, ".so"].concat(),
    };
    let library_name = library_file_name.to_object(&thread).await?;
    Ok(Some(library_name))
}

/// Zero-refcount fast path for `java/lang/System.nanoTime()J`.
///
/// # Errors
/// Returns an error if the monotonic clock is unavailable.
pub fn nano_time_fast<T: Thread + 'static>(
    _thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    if !args.is_empty() {
        return Ok(None);
    }
    let time = ristretto_gc::clock::monotonic_time_ns()
        .ok_or_else(|| InternalError("monotonic clock unavailable".to_owned()))?;
    // Java nanoTime has an arbitrary epoch and signed wrapping subtraction.
    Ok(Some(BorrowedReturn::Long(time.cast_signed())))
}

#[intrinsic_method("java/lang/System.nanoTime()J", Any, fast_sync = nano_time_fast)]
pub fn nano_time<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let time = ristretto_gc::clock::monotonic_time_ns()
        .ok_or_else(|| InternalError("monotonic clock unavailable".to_owned()))?;
    // Java nanoTime has an arbitrary epoch and signed wrapping subtraction.
    Ok(Some(Value::Long(time.cast_signed())))
}

#[intrinsic_method("java/lang/System.registerNatives()V", Any)]
pub async fn register_natives<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;

    if vm.java_major_version() <= JAVA_8.java() {
        thread
            .invoke("java.lang.System", "setJavaLangAccess()V", &[] as &[Value])
            .await?;
    }

    if vm.java_major_version() <= JAVA_17.java() {
        // Force the initialization of the system properties; this is required because no security
        // manager is installed and when System::initPhase1() is called, the resulting call chain:
        //
        // System::initPhase1()
        //   System::setJavaLangAccess()
        //     SharedSecrets::<clinit>()
        //       MethodHandles::<clinit>()
        //         MethodHandleStatics::<clinit>()
        //           GetPropertyAction.privilegedGetProperties()
        //             System::getProperties()
        //
        // will eventually call System::getProperty() which fails if this is not initialized.
        thread
            .invoke(
                "java.lang.System",
                "setProperties(Ljava/util/Properties;)V",
                &[Value::Object(None)],
            )
            .await?;
    }

    Ok(None)
}

#[intrinsic_method("java/lang/System.setIn0(Ljava/io/InputStream;)V", Any)]
pub async fn set_in_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let input_stream = parameters.pop_reference()?;
    let system = thread.class("java.lang.System").await?;
    let value = Value::Object(input_stream);
    system.set_static_value_unchecked("in", value)?;
    Ok(None)
}

#[intrinsic_method("java/lang/System.setOut0(Ljava/io/PrintStream;)V", Any)]
pub async fn set_out_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_stream = parameters.pop_reference()?;
    let system = thread.class("java.lang.System").await?;
    let value = Value::Object(print_stream);
    system.set_static_value_unchecked("out", value)?;
    Ok(None)
}

#[intrinsic_method("java/lang/System.setErr0(Ljava/io/PrintStream;)V", Any)]
pub async fn set_err_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_stream = parameters.pop_reference()?;
    let system = thread.class("java.lang.System").await?;
    let value = Value::Object(print_stream);
    system.set_static_value_unchecked("err", value)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    use ristretto_gc::GarbageCollector;
    use ristretto_types::Error::JavaError;

    async fn reference_array<T: Thread + 'static>(
        thread: &Arc<T>,
        name: &str,
        elements: Vec<Value>,
    ) -> Result<Value> {
        let class = thread.class(name).await?;
        Ok(Value::Object(Some(GcObject::try_from_reference_values(
            thread.vm()?.garbage_collector(),
            &class,
            &elements,
        )?)))
    }

    #[tokio::test]
    async fn test_arraycopy_covariant_reference_arrays() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let first = "first".to_object(&thread).await?;
        let second = "second".to_object(&thread).await?;
        let source = reference_array(
            &thread,
            "[Ljava/lang/String;",
            vec![first.clone(), second.clone()],
        )
        .await?;
        let destination = reference_array(
            &thread,
            "[Ljava/lang/CharSequence;",
            vec![Value::Object(None); 3],
        )
        .await?;
        arraycopy(
            thread,
            Parameters::new(vec![
                source,
                Value::Int(0),
                destination.clone(),
                Value::Int(1),
                Value::Int(2),
            ]),
        )?;
        let (_, elements) = destination.as_class_vec_ref()?;
        assert_eq!(&*elements, &[Value::Object(None), first, second]);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_narrowing_preserves_valid_prefix() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let string = "copied".to_object(&thread).await?;
        let unchanged = "unchanged".to_object(&thread).await?;
        let object = Value::Object(Some(GcObject::try_new_instance(
            vm.garbage_collector(),
            &thread.class("java/lang/Object").await?,
        )?));
        let source = reference_array(
            &thread,
            "[Ljava/lang/Object;",
            vec![Value::Object(None), string.clone(), object],
        )
        .await?;
        let destination =
            reference_array(&thread, "[Ljava/lang/String;", vec![unchanged.clone(); 3]).await?;
        let result = arraycopy(
            thread,
            Parameters::new(vec![
                source,
                Value::Int(0),
                destination.clone(),
                Value::Int(0),
                Value::Int(3),
            ]),
        );
        assert!(matches!(result, Err(JavaError(ArrayStoreException(_)))));
        let (_, elements) = destination.as_class_vec_ref()?;
        assert_eq!(&*elements, &[Value::Object(None), string, unchanged]);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_nested_and_primitive_array_elements() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let nested = reference_array(&thread, "[Ljava/lang/String;", vec![]).await?;
        let primitive = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32],
        )?));
        let source = reference_array(
            &thread,
            "[Ljava/lang/Object;",
            vec![nested.clone(), primitive.clone()],
        )
        .await?;
        let destination = reference_array(
            &thread,
            "[Ljava/lang/Cloneable;",
            vec![Value::Object(None); 2],
        )
        .await?;
        arraycopy(
            thread.clone(),
            Parameters::new(vec![
                source.clone(),
                Value::Int(0),
                destination.clone(),
                Value::Int(0),
                Value::Int(2),
            ]),
        )?;
        {
            let (_, elements) = destination.as_class_vec_ref()?;
            assert_eq!(&*elements, &[nested.clone(), primitive]);
        }
        let destination = reference_array(
            &thread,
            "[[Ljava/lang/Object;",
            vec![Value::Object(None); 2],
        )
        .await?;
        let result = arraycopy(
            thread,
            Parameters::new(vec![
                source,
                Value::Int(0),
                destination.clone(),
                Value::Int(0),
                Value::Int(2),
            ]),
        );
        assert!(matches!(result, Err(JavaError(ArrayStoreException(_)))));
        let (_, elements) = destination.as_class_vec_ref()?;
        assert_eq!(&*elements, &[nested, Value::Object(None)]);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_rejects_nonarrays_and_mismatched_primitive_arrays() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let object = "not an array".to_object(&thread).await?;
        let ints = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32],
        )?));
        let longs = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_LONG_ARRAY,
            &[1i64],
        )?));
        for (source, destination) in [(object.clone(), object), (ints, longs)] {
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    source,
                    Value::Int(0),
                    destination,
                    Value::Int(0),
                    Value::Int(1),
                ]),
            );
            assert!(matches!(result, Err(JavaError(ArrayStoreException(_)))));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_reference_bounds_leave_destination_unchanged() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let source =
            reference_array(&thread, "[Ljava/lang/Object;", vec![Value::Object(None)]).await?;
        let initial = "initial".to_object(&thread).await?;
        let destination =
            reference_array(&thread, "[Ljava/lang/String;", vec![initial.clone()]).await?;
        for (source_position, destination_position) in [(1, 0), (0, 1)] {
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    source.clone(),
                    Value::Int(source_position),
                    destination.clone(),
                    Value::Int(destination_position),
                    Value::Int(1),
                ]),
            );
            assert!(matches!(
                result,
                Err(JavaError(ArrayIndexOutOfBoundsException { .. }))
            ));
            let (_, elements) = destination.as_class_vec_ref()?;
            assert_eq!(&*elements, std::slice::from_ref(&initial));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_null_throws_npe() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let ints = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32, 2],
        )?));
        for (src, dst) in [
            (Value::Object(None), ints.clone()),
            (ints, Value::Object(None)),
            (Value::Object(None), Value::Object(None)),
        ] {
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![src, Value::Int(0), dst, Value::Int(0), Value::Int(0)]),
            );
            assert!(
                matches!(result, Err(JavaError(NullPointerException(_)))),
                "expected NullPointerException, got {result:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_array_store_precedes_bounds_and_covers_all_mismatches() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let non_array = "hello".to_object(&thread).await?;
        let ints = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32],
        )?));
        let bytes = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_BYTE_ARRAY,
            &[1i8],
        )?));
        let bools = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_BOOLEAN_ARRAY,
            &[1i8],
        )?));
        let objects =
            reference_array(&thread, "[Ljava/lang/Object;", vec![Value::Object(None)]).await?;

        for (src, dst) in [
            (non_array.clone(), ints.clone()),
            (ints.clone(), non_array.clone()),
            (bytes, bools),
            (ints.clone(), objects.clone()),
            (objects, ints),
        ] {
            // Even with negative indices/length, ArrayStoreException takes precedence per Java SE spec.
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    src,
                    Value::Int(-1),
                    dst,
                    Value::Int(-1),
                    Value::Int(-1),
                ]),
            );
            assert!(
                matches!(result, Err(JavaError(ArrayStoreException(_)))),
                "expected ArrayStoreException, got {result:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_negative_and_overflow_bounds_throw_aioobe() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let src = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32, 2, 3],
        )?));
        let dst = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[0i32, 0, 0],
        )?));

        for (src_pos, dst_pos, len) in [
            (-1, 0, 1),
            (0, -1, 1),
            (0, 0, -1),
            (2, 0, 2),
            (0, 2, 2),
            (i32::MAX, 0, 1),
            (0, i32::MAX, 1),
            (1, 0, i32::MAX),
        ] {
            let result = arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    src.clone(),
                    Value::Int(src_pos),
                    dst.clone(),
                    Value::Int(dst_pos),
                    Value::Int(len),
                ]),
            );
            assert!(
                matches!(
                    result,
                    Err(JavaError(ArrayIndexOutOfBoundsException { .. }))
                ),
                "expected ArrayIndexOutOfBoundsException for ({src_pos}, {dst_pos}, {len}), got {result:?}"
            );
        }

        // Exact boundary zero-length copy succeeds.
        arraycopy(
            thread,
            Parameters::new(vec![src, Value::Int(3), dst, Value::Int(3), Value::Int(0)]),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_overlapping_primitive_and_reference_arrays() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;

        // Primitive overlapping copy: shift right (dst_pos > src_pos) and shift left (dst_pos < src_pos).
        let ints = Value::Object(Some(GcObject::try_from_primitive_slice(
            vm.garbage_collector(),
            ristretto_gc::TYPE_ID_INT_ARRAY,
            &[1i32, 2, 3, 4, 5],
        )?));
        arraycopy(
            thread.clone(),
            Parameters::new(vec![
                ints.clone(),
                Value::Int(0),
                ints.clone(),
                Value::Int(2),
                Value::Int(3),
            ]),
        )?;
        assert_eq!(&*ints.as_int_vec_ref()?, &[1, 2, 1, 2, 3]);

        arraycopy(
            thread.clone(),
            Parameters::new(vec![
                ints.clone(),
                Value::Int(2),
                ints.clone(),
                Value::Int(0),
                Value::Int(3),
            ]),
        )?;
        assert_eq!(&*ints.as_int_vec_ref()?, &[1, 2, 3, 2, 3]);

        // Reference overlapping copy in both directions.
        let a = "a".to_object(&thread).await?;
        let b = "b".to_object(&thread).await?;
        let c = "c".to_object(&thread).await?;
        let d = "d".to_object(&thread).await?;
        let strings = reference_array(
            &thread,
            "[Ljava/lang/String;",
            vec![a.clone(), b.clone(), c.clone(), d.clone()],
        )
        .await?;
        arraycopy(
            thread.clone(),
            Parameters::new(vec![
                strings.clone(),
                Value::Int(0),
                strings.clone(),
                Value::Int(1),
                Value::Int(3),
            ]),
        )?;
        assert_eq!(
            &*strings.as_class_vec_ref()?.1,
            &[a.clone(), a.clone(), b.clone(), c.clone()]
        );

        arraycopy(
            thread,
            Parameters::new(vec![
                strings.clone(),
                Value::Int(2),
                strings.clone(),
                Value::Int(0),
                Value::Int(2),
            ]),
        )?;
        assert_eq!(
            &*strings.as_class_vec_ref()?.1,
            &[b.clone(), c.clone(), b, c]
        );
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_basic_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        arraycopy_vec(&source, 0, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&1));
        assert_eq!(destination.get(1), Some(&2));
        assert_eq!(destination.get(2), Some(&3));
        assert_eq!(destination.get(3), Some(&0)); // Unchanged
        assert_eq!(destination.get(4), Some(&0)); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_offset_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        // Copy from source[1..3] to destination[2..4]
        arraycopy_vec(&source, 1, &destination, 2, 2)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&0)); // Unchanged
        assert_eq!(destination.get(1), Some(&0)); // Unchanged
        assert_eq!(destination.get(2), Some(&2)); // source[1]
        assert_eq!(destination.get(3), Some(&3)); // source[2]
        assert_eq!(destination.get(4), Some(&0)); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_full_array_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![10, 20, 30]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        arraycopy_vec(&source, 0, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&10));
        assert_eq!(destination.get(1), Some(&20));
        assert_eq!(destination.get(2), Some(&30));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_zero_length() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        arraycopy_vec(&source, 0, &destination, 0, 0)?;
        let destination = destination.read();

        // Nothing should be copied
        assert_eq!(destination.first(), Some(&0));
        assert_eq!(destination.get(1), Some(&0));
        assert_eq!(destination.get(2), Some(&0));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_single_element() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![42]));
        let destination = Gc::new(&collector, RwLock::new(vec![0]));

        arraycopy_vec(&source, 0, &destination, 0, 1)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&42));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_copy_to_end() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        // Copy last 2 elements of source to last 2 positions of destination
        arraycopy_vec(&source, 3, &destination, 3, 2)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&0)); // Unchanged
        assert_eq!(destination.get(1), Some(&0)); // Unchanged
        assert_eq!(destination.get(2), Some(&0)); // Unchanged
        assert_eq!(destination.get(3), Some(&4)); // source[3]
        assert_eq!(destination.get(4), Some(&5)); // source[4]
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_overlapping_arrays_different_objects() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![10, 11, 12, 13, 14]));

        // This should work fine since they're different arrays
        arraycopy_vec(&source, 1, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&2)); // source[1]
        assert_eq!(destination.get(1), Some(&3)); // source[2]
        assert_eq!(destination.get(2), Some(&4)); // source[3]
        assert_eq!(destination.get(3), Some(&13)); // Unchanged
        assert_eq!(destination.get(4), Some(&14)); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_source_bounds_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0, 0, 0]));

        // Try to copy 3 elements starting from position 2 (would need source[2,3,4] but only have [0,1,2])
        let result = arraycopy_vec(&source, 2, &destination, 0, 2);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("source array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_destination_bounds_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Try to copy 3 elements to position 1 (would need dest[1,2,3] but only have [0,1,2])
        let result = arraycopy_vec(&source, 0, &destination, 1, 3);
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("destination array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_source_position_out_of_bounds() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Try to start copying from position 3 (doesn't exist)
        let result = arraycopy_vec(&source, 3, &destination, 0, 1);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("source array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_destination_position_out_of_bounds() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Try to start copying to position 3 (doesn't exist)
        let result = arraycopy_vec(&source, 0, &destination, 3, 1);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("destination array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_exact_boundary() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1, 2, 3]));
        let destination = Gc::new(&collector, RwLock::new(vec![0, 0, 0]));

        // Copy exactly to the boundary; should work
        arraycopy_vec(&source, 0, &destination, 0, 3)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&1));
        assert_eq!(destination.get(1), Some(&2));
        assert_eq!(destination.get(2), Some(&3));
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_empty_arrays() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));
        let destination = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));

        // Copying 0 elements from empty arrays should work
        arraycopy_vec(&source, 0, &destination, 0, 0)?;
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_empty_source_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));
        let destination = Gc::new(&collector, RwLock::new(vec![0]));

        // Try to copy from empty array
        let result = arraycopy_vec(&source, 0, &destination, 0, 1);
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("source array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_empty_destination_error() {
        let collector = GarbageCollector::new();
        let source = Gc::new(&collector, RwLock::new(vec![1]));
        let destination = Gc::new(&collector, RwLock::new(Vec::<i32>::new()));

        // Try to copy to empty array
        let result = arraycopy_vec(&source, 0, &destination, 0, 1);
        assert!(matches!(
            result,
            Err(JavaError(IllegalArgumentException(message))) if message.clone().contains("destination array index out of bounds")
        ));
    }

    #[test]
    fn test_arraycopy_vec_string_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source = Gc::new(
            &collector,
            RwLock::new(vec![
                "hello".to_string(),
                "world".to_string(),
                "test".to_string(),
            ]),
        );
        let destination = Gc::new(
            &collector,
            RwLock::new(vec![String::new(), String::new(), String::new()]),
        );

        arraycopy_vec(&source, 0, &destination, 0, 2)?;
        let destination = destination.read();

        assert_eq!(destination.first(), Some(&"hello".to_string()));
        assert_eq!(destination.get(1), Some(&"world".to_string()));
        assert_eq!(destination.get(2), Some(&String::new())); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_large_copy() -> Result<()> {
        let collector = GarbageCollector::new();
        let source_data: Vec<i32> = (0..1000).collect();
        let dest_data: Vec<i32> = vec![0; 1000];

        let source = Gc::new(&collector, RwLock::new(source_data));
        let destination = Gc::new(&collector, RwLock::new(dest_data));

        arraycopy_vec(&source, 100, &destination, 200, 500)?;
        let destination = destination.read();

        // Verify first few and last few elements
        assert_eq!(destination.get(200), Some(&100));
        assert_eq!(destination.get(201), Some(&101));
        assert_eq!(destination.get(699), Some(&599)); // 200 + 500 - 1

        // Verify boundaries weren't affected
        assert_eq!(destination.get(199), Some(&0)); // Before copy region
        assert_eq!(destination.get(700), Some(&0)); // After copy region
        Ok(())
    }

    #[tokio::test]
    async fn test_current_time_millis_retains_wall_clock_epoch() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| InternalError(error.to_string()))?
            .as_millis();
        let actual = current_time_millis(thread, Parameters::default())?
            .expect("currentTimeMillis result")
            .as_i64()?;
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| InternalError(error.to_string()))?
            .as_millis();
        let actual = u128::try_from(actual)?;
        assert!(before <= actual && actual <= after);
        Ok(())
    }

    #[tokio::test]
    async fn test_nano_time() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let before = ristretto_gc::clock::monotonic_time_ns().expect("clock available");
        let result = nano_time(thread.clone(), Parameters::default())?;
        let time = result.expect("nanoTime result").as_i64()?.cast_unsigned();
        let after = ristretto_gc::clock::monotonic_time_ns().expect("clock available");
        assert!(before <= time && time <= after);
        let later = nano_time(thread, Parameters::default())?
            .expect("nanoTime result")
            .as_i64()?
            .cast_unsigned();
        assert!(later >= time);
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_overlapping_same_array_forward_shift() -> Result<()> {
        let collector = GarbageCollector::new();
        // Test shifting elements to the right within the same array (like StringBuilder insert)
        let array = Gc::new(
            &collector,
            RwLock::new(vec!['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j']),
        );

        // Shift "cdef" to the right by 2 positions to make room for insertion
        // This simulates what StringBuilder does when inserting text
        arraycopy_vec(&array, 2, &array, 4, 4)?;
        let array = array.read();

        assert_eq!(array.first(), Some(&'a')); // Unchanged
        assert_eq!(array.get(1), Some(&'b')); // Unchanged
        assert_eq!(array.get(2), Some(&'c')); // Original position
        assert_eq!(array.get(3), Some(&'d')); // Original position
        assert_eq!(array.get(4), Some(&'c')); // Shifted from position 2
        assert_eq!(array.get(5), Some(&'d')); // Shifted from position 3
        assert_eq!(array.get(6), Some(&'e')); // Shifted from position 4
        assert_eq!(array.get(7), Some(&'f')); // Shifted from position 5
        assert_eq!(array.get(8), Some(&'i')); // Unchanged
        assert_eq!(array.get(9), Some(&'j')); // Unchanged
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_overlapping_same_array_backward_shift() -> Result<()> {
        let collector = GarbageCollector::new();
        // Test shifting elements to the left within the same array
        let array = Gc::new(
            &collector,
            RwLock::new(vec!['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h']),
        );

        // Shift "cdefgh" to the left by 1 position
        arraycopy_vec(&array, 2, &array, 1, 6)?;
        let array = array.read();

        assert_eq!(array.first(), Some(&'a')); // Unchanged
        assert_eq!(array.get(1), Some(&'c')); // Shifted from position 2
        assert_eq!(array.get(2), Some(&'d')); // Shifted from position 3
        assert_eq!(array.get(3), Some(&'e')); // Shifted from position 4
        assert_eq!(array.get(4), Some(&'f')); // Shifted from position 5
        assert_eq!(array.get(5), Some(&'g')); // Shifted from position 6
        assert_eq!(array.get(6), Some(&'h')); // Shifted from position 7
        assert_eq!(array.get(7), Some(&'h')); // Original value still here
        Ok(())
    }

    #[test]
    fn test_arraycopy_vec_non_overlapping_same_array() -> Result<()> {
        let collector = GarbageCollector::new();
        // Test copying within the same array but with non-overlapping regions
        let array = Gc::new(&collector, RwLock::new(vec![1, 2, 3, 4, 5, 6, 7, 8]));

        // Copy first 3 elements to positions 5-7 (no overlap)
        arraycopy_vec(&array, 0, &array, 5, 3)?;
        let array = array.read();

        assert_eq!(array.first(), Some(&1)); // Unchanged
        assert_eq!(array.get(1), Some(&2)); // Unchanged
        assert_eq!(array.get(2), Some(&3)); // Unchanged
        assert_eq!(array.get(3), Some(&4)); // Unchanged
        assert_eq!(array.get(4), Some(&5)); // Unchanged
        assert_eq!(array.get(5), Some(&1)); // Copied from position 0
        assert_eq!(array.get(6), Some(&2)); // Copied from position 1
        assert_eq!(array.get(7), Some(&3)); // Copied from position 2
        Ok(())
    }

    #[test]
    fn test_arraycopy_helpers_and_bounds_errors() {
        let src = [1, 2, 3];
        let mut dst = [0, 0, 0];
        assert!(arraycopy_helper(&src, usize::MAX, &mut dst, 0, 1).is_err());
        assert!(arraycopy_helper(&src, 0, &mut dst, usize::MAX, 1).is_err());
        assert!(arraycopy_helper(&src, 2, &mut dst, 0, 2).is_err());
        assert!(arraycopy_helper(&src, 0, &mut dst, 2, 2).is_err());

        let mut arr = [1, 2, 3];
        assert!(arraycopy_within_helper(&mut arr, usize::MAX, 0, 1).is_err());
        assert!(arraycopy_within_helper(&mut arr, 0, usize::MAX, 1).is_err());
        assert!(arraycopy_within_helper(&mut arr, 2, 0, 2).is_err());
        assert!(arraycopy_within_helper(&mut arr, 0, 2, 2).is_err());

        assert!(check_arraycopy_bounds(-1, 5, 0, 5, 1).is_err());
        assert!(check_arraycopy_bounds(0, 5, -1, 5, 1).is_err());
        assert!(check_arraycopy_bounds(0, 5, 0, 5, -1).is_err());
        assert!(check_arraycopy_bounds(3, 5, 0, 5, 3).is_err());
        assert!(check_arraycopy_bounds(0, 5, 3, 5, 3).is_err());
    }

    #[tokio::test]
    async fn test_array_assignability_matrix() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let int_arr_2d = thread.class("[[I").await?;
        let long_arr_2d = thread.class("[[J").await?;
        let obj_arr_2d = thread.class("[[Ljava/lang/Object;").await?;
        let cs_arr_2d = thread.class("[[Ljava/lang/CharSequence;").await?;
        let str_arr_2d = thread.class("[[Ljava/lang/String;").await?;
        let clone_arr_1d = thread.class("[Ljava/lang/Cloneable;").await?;
        let str_arr_1d = thread.class("[Ljava/lang/String;").await?;
        let int_arr_3d = thread.class("[[[I").await?;
        let clone_arr_2d = thread.class("[[Ljava/lang/Cloneable;").await?;

        // is_ref_array_assignable_sync
        assert!(is_ref_array_assignable_sync(&int_arr_2d, &int_arr_2d)?);
        assert!(!is_ref_array_assignable_sync(&int_arr_2d, &long_arr_2d)?);
        assert!(!is_ref_array_assignable_sync(&int_arr_2d, &obj_arr_2d)?);
        assert!(is_ref_array_assignable_sync(&cs_arr_2d, &str_arr_2d)?);
        assert!(is_ref_array_assignable_sync(&clone_arr_1d, &int_arr_2d)?);
        assert!(!is_ref_array_assignable_sync(&str_arr_1d, &str_arr_2d)?);
        assert!(!is_ref_array_assignable_sync(&obj_arr_2d, &str_arr_1d)?);

        // is_element_assignable_to_component
        let prim_int =
            GcObject::try_from_primitive_slice(gc, ristretto_gc::TYPE_ID_INT_ARRAY, &[1i32])?;
        assert!(is_element_assignable_to_component(
            &clone_arr_1d,
            &prim_int
        )?);
        assert!(!is_element_assignable_to_component(&str_arr_1d, &prim_int)?);
        assert!(is_element_assignable_to_component(&int_arr_2d, &prim_int)?);
        assert!(!is_element_assignable_to_component(
            &long_arr_2d,
            &prim_int
        )?);
        assert!(!is_element_assignable_to_component(&int_arr_3d, &prim_int)?);

        let str_arr_obj = GcObject::try_from_reference_values(gc, &str_arr_1d, &[])?;
        assert!(is_element_assignable_to_component(
            &cs_arr_2d,
            &str_arr_obj
        )?);
        assert!(!is_element_assignable_to_component(
            &int_arr_2d,
            &str_arr_obj
        )?);
        assert!(!is_element_assignable_to_component(
            &str_arr_1d,
            &str_arr_obj
        )?);

        let nested_2d = GcObject::try_from_reference_values(gc, &int_arr_2d, &[])?;
        assert!(is_element_assignable_to_component(
            &clone_arr_2d,
            &nested_2d
        )?);
        assert!(!is_element_assignable_to_component(
            &str_arr_2d,
            &nested_2d
        )?);

        let s_val = "hello".to_object(&thread).await?;
        let Value::Object(Some(s_obj)) = s_val else {
            return Err(InternalError("expected string object".to_string()));
        };
        assert!(!is_element_assignable_to_component(&obj_arr_2d, &s_obj)?);
        let obj_arr_1d = thread.class("[Ljava/lang/Object;").await?;
        assert!(is_element_assignable_to_component(&obj_arr_1d, &s_obj)?);
        assert!(is_element_assignable_to_component(&str_arr_1d, &s_obj)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_fast_and_slow_edge_cases() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let src_i =
            GcObject::try_from_primitive_slice(gc, ristretto_gc::TYPE_ID_INT_ARRAY, &[1i32, 2])?;
        let dst_i =
            GcObject::try_from_primitive_slice(gc, ristretto_gc::TYPE_ID_INT_ARRAY, &[0i32, 0])?;
        let dst_j =
            GcObject::try_from_primitive_slice(gc, ristretto_gc::TYPE_ID_LONG_ARRAY, &[0i64, 0])?;

        let src_i_bo = ristretto_classloader::BorrowedObject::from_gc_object(&src_i);
        let dst_i_bo = ristretto_classloader::BorrowedObject::from_gc_object(&dst_i);
        let long_dst_bo = ristretto_classloader::BorrowedObject::from_gc_object(&dst_j);

        // Malformed args -> Ok(None)
        assert!(arraycopy_fast(&thread, &[])?.is_none());
        // Null src / null dst -> NPE
        assert!(
            arraycopy_fast(
                &thread,
                &[
                    BorrowedValue::Object(None),
                    BorrowedValue::Int(0),
                    BorrowedValue::Object(Some(dst_i_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Int(1),
                ],
            )
            .is_err()
        );
        assert!(
            arraycopy_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(src_i_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Object(None),
                    BorrowedValue::Int(0),
                    BorrowedValue::Int(1),
                ],
            )
            .is_err()
        );
        // Mismatched primitive arrays -> ArrayStoreException
        assert!(
            arraycopy_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(src_i_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Object(Some(long_dst_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Int(1),
                ],
            )
            .is_err()
        );
        // Matching primitive array fast path
        assert!(
            arraycopy_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(src_i_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Object(Some(dst_i_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Int(2),
                ],
            )?
            .is_some()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_fast_reference_arrays() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        // Matching reference array fast path & narrowing fallback -> Ok(None)
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let s1 = "a".to_object(&thread).await?;
        let s_arr =
            GcObject::try_from_reference_values(gc, &str_arr_cls, std::slice::from_ref(&s1))?;
        let o_arr = GcObject::try_from_reference_values(gc, &obj_arr_cls, &[s1])?;
        let s_bo = ristretto_classloader::BorrowedObject::from_gc_object(&s_arr);
        let o_bo = ristretto_classloader::BorrowedObject::from_gc_object(&o_arr);
        assert!(
            arraycopy_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(s_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Object(Some(o_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Int(1),
                ],
            )?
            .is_some()
        );
        assert!(
            arraycopy_fast(
                &thread,
                &[
                    BorrowedValue::Object(Some(o_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Object(Some(s_bo)),
                    BorrowedValue::Int(0),
                    BorrowedValue::Int(1),
                ],
            )?
            .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_arraycopy_slow_path_mismatches_and_narrowing() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let src_i =
            GcObject::try_from_primitive_slice(gc, ristretto_gc::TYPE_ID_INT_ARRAY, &[1i32, 2])?;
        let dst_i =
            GcObject::try_from_primitive_slice(gc, ristretto_gc::TYPE_ID_INT_ARRAY, &[0i32, 0])?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let s1 = "a".to_object(&thread).await?;
        let s_arr =
            GcObject::try_from_reference_values(gc, &str_arr_cls, std::slice::from_ref(&s1))?;
        let o_arr = GcObject::try_from_reference_values(gc, &obj_arr_cls, &[s1])?;

        // Slow path: non-array, primitive vs ref mismatch, zero length, narrowing success
        let plain = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        assert!(
            arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    plain,
                    Value::Int(0),
                    Value::Object(Some(dst_i.clone())),
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )
            .is_err()
        );
        assert!(
            arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(Some(src_i)),
                    Value::Int(0),
                    Value::Object(Some(s_arr.clone())),
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )
            .is_err()
        );
        assert_eq!(
            arraycopy(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(Some(o_arr.clone())),
                    Value::Int(0),
                    Value::Object(Some(s_arr.clone())),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        assert_eq!(
            arraycopy(
                thread,
                Parameters::new(vec![
                    Value::Object(Some(o_arr)),
                    Value::Int(0),
                    Value::Object(Some(s_arr)),
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_fast_time_hash_map_lib_and_init_properties() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        assert!(current_time_millis_fast(&thread, &[BorrowedValue::Int(1)])?.is_none());
        assert!(current_time_millis_fast(&thread, &[])?.is_some());
        assert!(nano_time_fast(&thread, &[BorrowedValue::Int(1)])?.is_none());
        assert!(nano_time_fast(&thread, &[])?.is_some());

        assert!(matches!(
            identity_hash_code_fast(&thread, &[BorrowedValue::Object(None)])?,
            Some(BorrowedReturn::Int(0))
        ));
        assert!(identity_hash_code_fast(&thread, &[])?.is_none());
        let obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        if let Value::Object(Some(gc_obj)) = &obj {
            let bo = ristretto_classloader::BorrowedObject::from_gc_object(gc_obj);
            assert!(
                identity_hash_code_fast(&thread, &[BorrowedValue::Object(Some(bo))])?.is_some()
            );
        }
        assert_eq!(
            identity_hash_code(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Int(0))
        );
        let mapped = map_library_name(
            thread.clone(),
            Parameters::new(vec!["demo".to_object(&thread).await?]),
        )
        .await?
        .expect("mapped")
        .as_string()?;
        assert!(mapped.contains("demo"));

        let props = thread
            .object("java/util/Properties", "", &[] as &[Value])
            .await?;
        let initialized = init_properties(thread, Parameters::new(vec![props]))
            .await?
            .expect("props");
        assert!(!initialized.is_null());
        Ok(())
    }
}
