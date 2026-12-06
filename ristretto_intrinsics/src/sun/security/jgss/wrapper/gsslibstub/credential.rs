use super::{ops, read_p_mech, throw_gss_exception};
use crate::sun::security::jgss::wrapper::ffi::state;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.acquireCred(JII)J", Any)]
pub async fn acquire_cred<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let usage = parameters.pop_int()?;
    let lifetime = parameters.pop_int()?;
    let p_name = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::acquire_cred(&gss, p_mech, p_name, lifetime, usage) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getCredName(J)J", Any)]
pub async fn get_cred_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_cred_name(&gss, p_mech, p_cred) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getCredTime(J)I", Any)]
pub async fn get_cred_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_cred_time(&gss, p_mech, p_cred) {
        Ok(time) => Ok(Some(Value::Int(time))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getCredUsage(J)I", Any)]
pub async fn get_cred_usage<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_cred_usage(&gss, p_mech, p_cred) {
        Ok(usage) => Ok(Some(Value::Int(usage))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.releaseCred(J)J", Any)]
pub async fn release_cred<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::release_cred(&gss, p_mech, p_cred) {
        Ok(remaining) => Ok(Some(Value::Long(remaining))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}
