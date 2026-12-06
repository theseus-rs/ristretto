use super::{new_java_oid, ops, read_p_mech, signed_to_bytes, throw_gss_exception};
use crate::sun::security::jgss::wrapper::ffi::{
    GssErrorInfo, JAVA_GSS_BAD_MECH, der_to_gss_oid_bytes, state,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

async fn new_java_oid_array<T: Thread + 'static>(
    thread: &Arc<T>,
    oids: &[Vec<u8>],
) -> Result<Value> {
    let mut elements = Vec::with_capacity(oids.len());
    for oid in oids {
        elements.push(new_java_oid(thread, oid).await?);
    }
    let arr_class = thread.class("[Lorg/ietf/jgss/Oid;").await?;
    let reference = Reference::try_from((arr_class, elements))?;
    let vm = thread.vm()?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?)
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getMechPtr([B)J", Any)]
pub async fn get_mech_ptr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let oid_der_encoding = Value::Object(parameters.pop_reference()?);
    if oid_der_encoding.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_BAD_MECH)).await);
    }
    let der = signed_to_bytes(&oid_der_encoding.as_byte_vec_ref()?);
    let Some(body) = der_to_gss_oid_bytes(&der) else {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_BAD_MECH)).await);
    };
    let gss = state(thread.as_ref())?;
    match ops::get_mech_ptr(&gss, body) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.indicateMechs()[Lorg/ietf/jgss/Oid;",
    Any
)]
pub async fn indicate_mechs<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let gss = state(thread.as_ref())?;
    let Some(oids) = ops::indicate_mechs(&gss) else {
        return Ok(Some(Value::Object(None)));
    };
    Ok(Some(new_java_oid_array(&thread, &oids).await?))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.init(Ljava/lang/String;Z)Z", Any)]
pub fn init<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let debug = parameters.pop_bool()?;
    let lib_name = Value::Object(parameters.pop_reference()?);
    if lib_name.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let name_str = lib_name.as_string()?;
    if name_str.is_empty() {
        return Ok(Some(Value::from(false)));
    }
    let gss = state(thread.as_ref())?;
    let loaded = ops::init_library(&gss, &name_str, debug);
    Ok(Some(Value::from(loaded)))
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.inquireNamesForMech()[Lorg/ietf/jgss/Oid;",
    Any
)]
pub async fn inquire_names_for_mech<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::inquire_names_for_mech(&gss, p_mech) {
        Ok(oids) => Ok(Some(new_java_oid_array(&thread, &oids).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}
