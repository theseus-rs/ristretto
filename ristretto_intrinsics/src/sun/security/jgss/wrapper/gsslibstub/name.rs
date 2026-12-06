use super::{new_byte_array, new_java_oid, ops, read_p_mech, signed_to_bytes, throw_gss_exception};
use crate::sun::security::jgss::wrapper::ffi::{
    GssErrorInfo, JAVA_GSS_BAD_NAME, der_to_gss_oid_bytes, state,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

async fn read_oid_body<T: Thread + 'static>(
    thread: &Arc<T>,
    oid_val: &Value,
) -> Result<Option<Vec<u8>>> {
    if oid_val.is_null() {
        return Ok(None);
    }
    let oid_class = thread.class("org/ietf/jgss/Oid").await?;
    let get_der = oid_class.try_get_method("getDER", "()[B")?;
    let Some(der_val) = thread
        .execute(&oid_class, &get_der, std::slice::from_ref(oid_val))
        .await?
    else {
        return Ok(None);
    };
    if der_val.is_null() {
        return Ok(None);
    }
    let der = signed_to_bytes(&der_val.as_byte_vec_ref()?);
    Ok(der_to_gss_oid_bytes(&der).map(<[u8]>::to_vec))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.canonicalizeName(J)J", Any)]
pub async fn canonicalize_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::canonicalize_name(&gss, p_mech, p_name) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.compareName(JJ)Z", Any)]
pub async fn compare_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name2 = parameters.pop_long()?;
    let p_name1 = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::compare_name(&gss, p_mech, p_name1, p_name2) {
        Ok(equal) => Ok(Some(Value::from(equal))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.displayName(J)[Ljava/lang/Object;",
    Any
)]
pub async fn display_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    let (name_str, type_oid) = match ops::display_name(&gss, p_mech, p_name) {
        Ok(res) => res,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };
    let str_val = name_str.to_object(&thread).await?;
    let oid_val = match type_oid {
        Some(body) => new_java_oid(&thread, &body).await?,
        None => Value::Object(None),
    };
    let arr_class = thread.class("[Ljava/lang/Object;").await?;
    let reference = Reference::try_from((arr_class, vec![str_val, oid_val]))?;
    let vm = thread.vm()?;
    Ok(Some(
        Value::try_new_object_async(vm.garbage_collector(), reference).await?,
    ))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.exportName(J)[B", Any)]
pub async fn export_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::export_name(&gss, p_mech, p_name) {
        Ok(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.importName([BLorg/ietf/jgss/Oid;)J",
    Any
)]
pub async fn import_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let type_oid_val = Value::Object(parameters.pop_reference()?);
    let name_val = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if name_val.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_BAD_NAME)).await);
    }
    let name_bytes = signed_to_bytes(&name_val.as_byte_vec_ref()?);
    let type_body = read_oid_body(&thread, &type_oid_val).await?;
    let gss = state(thread.as_ref())?;
    match ops::import_name(&gss, p_mech, &name_bytes, type_body.as_deref()) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.releaseName(J)V", Any)]
pub async fn release_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::release_name(&gss, p_mech, p_name) {
        Ok(()) => Ok(None),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}
