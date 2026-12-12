use super::{new_byte_array, ops, read_p_mech, signed_to_bytes, throw_gss_exception};
use crate::sun::security::jgss::wrapper::ffi::{
    GSS_S_DUPLICATE_TOKEN, GSS_S_GAP_TOKEN, GSS_S_OLD_TOKEN, GSS_S_UNSEQ_TOKEN, GssErrorInfo,
    JAVA_GSS_FAILURE, state,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

async fn apply_supplementary_prop<T: Thread + 'static>(
    thread: &Arc<T>,
    prop: &Value,
    supp_bits: u32,
    minor: i32,
    minor_msg: Option<String>,
) -> Result<()> {
    if prop.is_null() || supp_bits == 0 {
        return Ok(());
    }
    let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
    let set_supp =
        prop_class.try_get_method("setSupplementaryStates", "(ZZZZILjava/lang/String;)V")?;
    let msg_val = match minor_msg {
        Some(msg) => msg.to_object(thread).await?,
        None => Value::Object(None),
    };
    let _ = thread
        .execute(
            &prop_class,
            &set_supp,
            &[
                prop.clone(),
                Value::from((supp_bits & GSS_S_DUPLICATE_TOKEN) != 0),
                Value::from((supp_bits & GSS_S_OLD_TOKEN) != 0),
                Value::from((supp_bits & GSS_S_UNSEQ_TOKEN) != 0),
                Value::from((supp_bits & GSS_S_GAP_TOKEN) != 0),
                Value::Int(minor),
                msg_val,
            ],
        )
        .await?;
    Ok(())
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getMic(JI[B)[B", Any)]
pub async fn get_mic<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let msg = Value::Object(parameters.pop_reference()?);
    let qop = parameters.pop_int()?;
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if msg.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let msg_bytes = signed_to_bytes(&msg.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    match ops::get_mic(&gss, p_mech, p_context, qop, &msg_bytes) {
        Ok(tok) => Ok(Some(new_byte_array(&thread, &tok).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.unwrap(J[BLorg/ietf/jgss/MessageProp;)[B",
    Any
)]
pub async fn unwrap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = Value::Object(parameters.pop_reference()?);
    let msg_token = Value::Object(parameters.pop_reference()?);
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if msg_token.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let tok_bytes = signed_to_bytes(&msg_token.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    let outcome = match ops::unwrap(&gss, p_mech, p_context, &tok_bytes) {
        Ok(o) => o,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };
    if !prop.is_null() {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let set_priv = prop_class.try_get_method("setPrivacy", "(Z)V")?;
        let set_qop = prop_class.try_get_method("setQOP", "(I)V")?;
        let _ = thread
            .execute(
                &prop_class,
                &set_priv,
                &[prop.clone(), Value::from(outcome.conf_state)],
            )
            .await?;
        let _ = thread
            .execute(
                &prop_class,
                &set_qop,
                &[prop.clone(), Value::Int(outcome.qop)],
            )
            .await?;
        apply_supplementary_prop(
            &thread,
            &prop,
            outcome.supp_bits,
            outcome.minor,
            outcome.minor_msg,
        )
        .await?;
    }
    Ok(Some(new_byte_array(&thread, &outcome.plain).await?))
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.verifyMic(J[B[BLorg/ietf/jgss/MessageProp;)V",
    Any
)]
pub async fn verify_mic<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = Value::Object(parameters.pop_reference()?);
    let msg = Value::Object(parameters.pop_reference()?);
    let token = Value::Object(parameters.pop_reference()?);
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if token.is_null() || msg.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let tok_bytes = signed_to_bytes(&token.as_byte_vec_ref()?);
    let msg_bytes = signed_to_bytes(&msg.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    let outcome = match ops::verify_mic(&gss, p_mech, p_context, &tok_bytes, &msg_bytes) {
        Ok(o) => o,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };
    if !prop.is_null() {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let set_qop = prop_class.try_get_method("setQOP", "(I)V")?;
        let _ = thread
            .execute(
                &prop_class,
                &set_qop,
                &[prop.clone(), Value::Int(outcome.qop)],
            )
            .await?;
        apply_supplementary_prop(
            &thread,
            &prop,
            outcome.supp_bits,
            outcome.minor,
            outcome.minor_msg,
        )
        .await?;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.wrap(J[BLorg/ietf/jgss/MessageProp;)[B",
    Any
)]
pub async fn wrap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let prop = Value::Object(parameters.pop_reference()?);
    let msg = Value::Object(parameters.pop_reference()?);
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if msg.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let (conf_req, qop_req) = if prop.is_null() {
        (false, 0)
    } else {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let get_priv = prop_class.try_get_method("getPrivacy", "()Z")?;
        let get_qop = prop_class.try_get_method("getQOP", "()I")?;
        let priv_v = match thread
            .execute(&prop_class, &get_priv, std::slice::from_ref(&prop))
            .await?
        {
            Some(v) => v.as_bool()?,
            None => false,
        };
        let qop_v = match thread
            .execute(&prop_class, &get_qop, std::slice::from_ref(&prop))
            .await?
        {
            Some(v) => v.as_i32()?,
            None => 0,
        };
        (priv_v, qop_v)
    };
    let msg_bytes = signed_to_bytes(&msg.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    let (wrapped, conf_state) =
        match ops::wrap(&gss, p_mech, p_context, &msg_bytes, conf_req, qop_req) {
            Ok(res) => res,
            Err(err) => return Err(throw_gss_exception(&thread, err).await),
        };
    if !prop.is_null() {
        let prop_class = thread.class("org/ietf/jgss/MessageProp").await?;
        let set_priv = prop_class.try_get_method("setPrivacy", "(Z)V")?;
        let _ = thread
            .execute(&prop_class, &set_priv, &[prop, Value::from(conf_state)])
            .await?;
    }
    Ok(Some(new_byte_array(&thread, &wrapped).await?))
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.wrapSizeLimit(JIII)I", Any)]
pub async fn wrap_size_limit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let out_size = parameters.pop_int()?;
    let qop = parameters.pop_int()?;
    let flags = parameters.pop_int()?;
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::wrap_size_limit(&gss, p_mech, p_context, flags, qop, out_size) {
        Ok(limit) => Ok(Some(Value::Int(limit))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}
