use ristretto_classfile::VersionSpecification::{Any, Between, LessThanOrEqual};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17};
use ristretto_classloader::{FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.clearCallSiteContext(Ljava/lang/invoke/MethodHandleNatives$CallSiteContext;)V",
    Between(JAVA_11, JAVA_17)
)]
pub fn clear_call_site_context<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    // This method is called to clear the context for a call site, typically during garbage
    // collection or when invalidating call sites. The CallSiteContext object contains references
    // that may need to be cleared. This is currently a no-op as ristretto does not currently
    // maintain separate call site context tracking.
    let _context = parameters.pop()?;
    Ok(None)
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.getConstant(I)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_constant<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _which = parameters.pop_int()?;
    // Constants defined in MethodHandleNatives:
    // GC_COUNT_MAX = 0: Maximum garbage collection count (0 = no limit)
    // Other indices are reserved and return 0
    let result = 0;
    Ok(Some(Value::Int(result)))
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.getNamedCon(I[Ljava/lang/Object;)I",
    Any
)]
pub async fn get_named_con<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let box_array = parameters.pop()?;
    let which = parameters.pop_int()?;

    // Named constants; these are internal VM constants that can be queried by index
    // The name is stored in box_array[0] if found
    // Returns the constant value, or -1 if not found

    let constants: &[(&str, i32)] = &[
        ("GC_COUNT_MAX", 0),
        ("MN_IS_METHOD", 0x0001_0000),
        ("MN_IS_CONSTRUCTOR", 0x0002_0000),
        ("MN_IS_FIELD", 0x0004_0000),
        ("MN_IS_TYPE", 0x0008_0000),
        ("MN_CALLER_SENSITIVE", 0x0010_0000),
        ("MN_REFERENCE_KIND_SHIFT", 24),
        ("MN_REFERENCE_KIND_MASK", 0x0F00_0000),
        ("MN_SEARCH_SUPERCLASSES", 0x0010_0000),
        ("MN_SEARCH_INTERFACES", 0x0020_0000),
        ("T_BOOLEAN", 4),
        ("T_CHAR", 5),
        ("T_FLOAT", 6),
        ("T_DOUBLE", 7),
        ("T_BYTE", 8),
        ("T_SHORT", 9),
        ("T_INT", 10),
        ("T_LONG", 11),
        ("T_OBJECT", 12),
        ("T_ARRAY", 13),
        ("T_VOID", 14),
        ("T_ADDRESS", 15),
        ("T_NARROWOOP", 16),
        ("T_METADATA", 17),
        ("T_NARROWKLASS", 18),
        ("T_CONFLICT", 19),
        ("REF_getField", 1),
        ("REF_getStatic", 2),
        ("REF_putField", 3),
        ("REF_putStatic", 4),
        ("REF_invokeVirtual", 5),
        ("REF_invokeStatic", 6),
        ("REF_invokeSpecial", 7),
        ("REF_newInvokeSpecial", 8),
        ("REF_invokeInterface", 9),
    ];

    let which_usize = usize::try_from(which).unwrap_or(usize::MAX);
    let (name, value) = if let Some((name, value)) = constants.get(which_usize) {
        (Some(*name), *value)
    } else {
        (None, -1)
    };

    if let Some(name) = name {
        if !box_array.is_null() {
            let name_value = name.to_object(&thread).await?;
            let mut array_ref = box_array.as_reference_mut()?;
            if let FlatReferenceMut::Array(arr) = &mut *array_ref
                && !arr.is_empty()
            {
                arr.set(0, name_value)?;
            }
        }
        Ok(Some(Value::Int(value)))
    } else {
        Ok(Some(Value::Int(-1)))
    }
}

#[intrinsic_method("java/lang/invoke/MethodHandleNatives.registerNatives()V", Any)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.setCallSiteTargetNormal(Ljava/lang/invoke/CallSite;Ljava/lang/invoke/MethodHandle;)V",
    Any
)]
pub fn set_call_site_target_normal<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let method_handle = parameters.pop()?;
    let call_site = parameters.pop()?;
    let mut call_site = call_site.as_object_mut()?;
    call_site.set_value("target", method_handle)?;
    Ok(None)
}

#[intrinsic_method(
    "java/lang/invoke/MethodHandleNatives.setCallSiteTargetVolatile(Ljava/lang/invoke/CallSite;Ljava/lang/invoke/MethodHandle;)V",
    Any
)]
pub fn set_call_site_target_volatile<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let method_handle = parameters.pop()?;
    let call_site = parameters.pop()?;
    let mut call_site = call_site.as_object_mut()?;
    call_site.set_value("target", method_handle)?;
    Ok(None)
}
