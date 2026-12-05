use super::{new_byte_array, new_java_oid, ops, read_p_mech, signed_to_bytes, throw_gss_exception};
use crate::sun::security::jgss::wrapper::ffi::{
    ChannelBindingData, GSS_C_AF_INET, GSS_C_AF_NULLADDR, GSS_C_AF_UNSPEC, GssErrorInfo,
    JAVA_GSS_FAILURE, JAVA_GSS_NO_CONTEXT, state,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

async fn set_native_context<T: Thread + 'static>(
    thread: &Arc<T>,
    ctx_val: &Value,
    new_handle: i64,
) -> Result<()> {
    let ctx_class = thread
        .class("sun/security/jgss/wrapper/NativeGSSContext")
        .await?;
    if let Some(set_ctx) = ctx_class.method("setContext", "(J)V") {
        let _ = thread
            .execute(
                &ctx_class,
                &set_ctx,
                &[ctx_val.clone(), Value::Long(new_handle)],
            )
            .await?;
    } else {
        ctx_val
            .as_object_mut()?
            .set_value("pContext", Value::Long(new_handle))?;
    }
    Ok(())
}

async fn extract_channel_bindings<T: Thread + 'static>(
    thread: &Arc<T>,
    cb_val: &Value,
) -> Result<Option<ChannelBindingData>> {
    if cb_val.is_null() {
        return Ok(None);
    }

    let is_tls_cb = {
        let obj = cb_val.as_object_ref()?;
        let mut cls = Some(obj.class().clone());
        let mut found = false;
        while let Some(current) = cls {
            if current.name() == "sun/security/jgss/krb5/internal/TlsChannelBindingImpl" {
                found = true;
                break;
            }
            cls = current.parent()?;
        }
        found
    };

    let default_addr_type = if is_tls_cb {
        GSS_C_AF_UNSPEC
    } else {
        GSS_C_AF_NULLADDR
    };

    let cb_class = thread.class("org/ietf/jgss/ChannelBinding").await?;
    let inet_class = thread.class("java/net/InetAddress").await?;
    let get_addr = inet_class.try_get_method("getAddress", "()[B")?;

    let get_init = cb_class.try_get_method("getInitiatorAddress", "()Ljava/net/InetAddress;")?;
    let init_addr_val = thread
        .execute(&cb_class, &get_init, std::slice::from_ref(cb_val))
        .await?
        .unwrap_or(Value::Object(None));
    let (initiator_addrtype, initiator_address) = if init_addr_val.is_null() {
        (default_addr_type, Vec::new())
    } else {
        let bytes_val = thread
            .execute(&inet_class, &get_addr, &[init_addr_val])
            .await?
            .unwrap_or(Value::Object(None));
        if bytes_val.is_null() {
            (default_addr_type, Vec::new())
        } else {
            (
                GSS_C_AF_INET,
                signed_to_bytes(&bytes_val.as_byte_vec_ref()?),
            )
        }
    };

    let get_acc = cb_class.try_get_method("getAcceptorAddress", "()Ljava/net/InetAddress;")?;
    let acc_addr_val = thread
        .execute(&cb_class, &get_acc, std::slice::from_ref(cb_val))
        .await?
        .unwrap_or(Value::Object(None));
    let (acceptor_addrtype, acceptor_address) = if acc_addr_val.is_null() {
        (default_addr_type, Vec::new())
    } else {
        let bytes_val = thread
            .execute(&inet_class, &get_addr, &[acc_addr_val])
            .await?
            .unwrap_or(Value::Object(None));
        if bytes_val.is_null() {
            (default_addr_type, Vec::new())
        } else {
            (
                GSS_C_AF_INET,
                signed_to_bytes(&bytes_val.as_byte_vec_ref()?),
            )
        }
    };

    let get_app = cb_class.try_get_method("getApplicationData", "()[B")?;
    let app_val = thread
        .execute(&cb_class, &get_app, std::slice::from_ref(cb_val))
        .await?
        .unwrap_or(Value::Object(None));
    let application_data = if app_val.is_null() {
        Vec::new()
    } else {
        signed_to_bytes(&app_val.as_byte_vec_ref()?)
    };

    Ok(Some(ChannelBindingData {
        initiator_addrtype,
        initiator_address,
        acceptor_addrtype,
        acceptor_address,
        application_data,
    }))
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.acceptContext(JLorg/ietf/jgss/ChannelBinding;[BLsun/security/jgss/wrapper/NativeGSSContext;)[B",
    Any
)]
#[expect(clippy::too_many_lines)]
pub async fn accept_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = Value::Object(parameters.pop_reference()?);
    let in_token = Value::Object(parameters.pop_reference()?);
    let cb = Value::Object(parameters.pop_reference()?);
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);

    if context.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT)).await);
    }
    let p_context = context.as_object_ref()?.value("pContext")?.as_i64()?;
    let cb_data = extract_channel_bindings(&thread, &cb).await?;
    let in_bytes = if in_token.is_null() {
        Vec::new()
    } else {
        signed_to_bytes(&in_token.as_byte_vec_ref()?)
    };

    let gss = state(thread.as_ref())?;
    let outcome =
        match ops::accept_context(&gss, p_mech, p_cred, cb_data.as_ref(), &in_bytes, p_context) {
            Ok(o) => o,
            Err(err) => return Err(throw_gss_exception(&thread, err).await),
        };

    if let Some(new_h) = outcome.new_context_handle {
        set_native_context(&thread, &context, new_h).await?;
    }

    if let Some(err) = outcome.error {
        return Err(throw_gss_exception(&thread, err).await);
    }

    let src_name_obj = if let Some(src_h) = outcome.src_name_handle {
        Some(
            thread
                .object(
                    "sun/security/jgss/wrapper/GSSNameElement",
                    "JLsun/security/jgss/wrapper/GSSLibStub;",
                    &[Value::Long(src_h), receiver.clone()],
                )
                .await?,
        )
    } else {
        None
    };

    let target_name_obj = if let Some(targ_h) = outcome.target_name_handle {
        Some(
            thread
                .object(
                    "sun/security/jgss/wrapper/GSSNameElement",
                    "JLsun/security/jgss/wrapper/GSSLibStub;",
                    &[Value::Long(targ_h), receiver],
                )
                .await?,
        )
    } else {
        None
    };

    let actual_mech_obj = if let Some(oid_body) = &outcome.actual_mech_oid {
        Some(new_java_oid(&thread, oid_body).await?)
    } else {
        None
    };

    let deleg_cred_obj = if let Some(deleg_h) = outcome.delegated_cred_handle {
        let src_arg = match &src_name_obj {
            Some(s) => s.clone(),
            None => context.as_object_ref()?.value("srcName")?,
        };
        let mech_arg = match &actual_mech_obj {
            Some(m) => m.clone(),
            None => Value::Object(None),
        };
        Some(
            thread
                .object(
                    "sun/security/jgss/wrapper/GSSCredElement",
                    "JLsun/security/jgss/wrapper/GSSNameElement;Lorg/ietf/jgss/Oid;",
                    &[Value::Long(deleg_h), src_arg, mech_arg],
                )
                .await?,
        )
    } else {
        None
    };

    {
        let mut obj = context.as_object_mut()?;
        obj.set_value("flags", Value::Int(outcome.flags.cast_signed()))?;
        if let Some(target_val) = target_name_obj {
            obj.set_value("targetName", target_val)?;
        }
        if let Some(src_val) = src_name_obj {
            obj.set_value("srcName", src_val)?;
        }
        if outcome.established {
            obj.set_value("isEstablished", Value::from(true))?;
            obj.set_value("lifetime", Value::Int(outcome.lifetime))?;
            if let Some(mech_val) = actual_mech_obj {
                obj.set_value("actualMech", mech_val)?;
            }
            if let Some(deleg_val) = deleg_cred_obj {
                obj.set_value("delegatedCred", deleg_val)?;
            }
        }
    }

    match outcome.out_token {
        Some(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.deleteContext(J)J", Any)]
pub async fn delete_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::delete_context(&gss, p_mech, p_context) {
        Ok(remaining) => Ok(Some(Value::Long(remaining))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.exportContext(J)[B", Any)]
pub async fn export_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::export_context(&gss, p_mech, p_context) {
        Ok(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.getContextMech(J)Lorg/ietf/jgss/Oid;",
    Any
)]
pub async fn get_context_mech<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_context_mech(&gss, p_mech, p_context) {
        Ok(Some(oid)) => Ok(Some(new_java_oid(&thread, &oid).await?)),
        Ok(None) => Ok(Some(Value::Object(None))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getContextName(JZ)J", Any)]
pub async fn get_context_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_src = parameters.pop_bool()?;
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_context_name(&gss, p_mech, p_context, is_src) {
        Ok(handle) => Ok(Some(Value::Long(handle))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.getContextTime(J)I", Any)]
pub async fn get_context_time<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::get_context_time(&gss, p_mech, p_context) {
        Ok(time) => Ok(Some(Value::Int(time))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.importContext([B)Lsun/security/jgss/wrapper/NativeGSSContext;",
    Any
)]
pub async fn import_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let inter_proc_token = Value::Object(parameters.pop_reference()?);
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    if inter_proc_token.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_FAILURE)).await);
    }
    let tok_bytes = signed_to_bytes(&inter_proc_token.as_byte_vec_ref()?);
    let gss = state(thread.as_ref())?;
    match ops::import_context(&gss, p_mech, &tok_bytes) {
        Ok(Some(handle)) => {
            let ctx = thread
                .object(
                    "sun/security/jgss/wrapper/NativeGSSContext",
                    "JLsun/security/jgss/wrapper/GSSLibStub;",
                    &[Value::Long(handle), receiver],
                )
                .await?;
            Ok(Some(ctx))
        }
        Ok(None) => Ok(Some(Value::Object(None))),
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}

#[intrinsic_method(
    "sun/security/jgss/wrapper/GSSLibStub.initContext(JJLorg/ietf/jgss/ChannelBinding;[BLsun/security/jgss/wrapper/NativeGSSContext;)[B",
    Any
)]
pub async fn init_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = Value::Object(parameters.pop_reference()?);
    let in_token = Value::Object(parameters.pop_reference()?);
    let cb = Value::Object(parameters.pop_reference()?);
    let target_name = parameters.pop_long()?;
    let p_cred = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);

    if context.is_null() {
        return Err(throw_gss_exception(&thread, GssErrorInfo::simple(JAVA_GSS_NO_CONTEXT)).await);
    }
    let (p_context, req_flags, lifetime) = {
        let obj = context.as_object_ref()?;
        (
            obj.value("pContext")?.as_i64()?,
            obj.value("flags")?.as_i32()?.cast_unsigned(),
            obj.value("lifetime")?.as_i32()?,
        )
    };
    let cb_data = extract_channel_bindings(&thread, &cb).await?;
    let in_bytes = if in_token.is_null() {
        None
    } else {
        Some(signed_to_bytes(&in_token.as_byte_vec_ref()?))
    };

    let gss = state(thread.as_ref())?;
    let outcome = match ops::init_context(
        &gss,
        p_mech,
        p_cred,
        target_name,
        cb_data.as_ref(),
        in_bytes.as_deref(),
        p_context,
        req_flags,
        lifetime,
    ) {
        Ok(o) => o,
        Err(err) => return Err(throw_gss_exception(&thread, err).await),
    };

    if let Some(new_h) = outcome.new_context_handle {
        set_native_context(&thread, &context, new_h).await?;
    }
    if let Some(err) = outcome.error {
        return Err(throw_gss_exception(&thread, err).await);
    }

    {
        let mut obj = context.as_object_mut()?;
        obj.set_value("flags", Value::Int(outcome.flags.cast_signed()))?;
        if outcome.established {
            obj.set_value("lifetime", Value::Int(outcome.lifetime))?;
            obj.set_value("isEstablished", Value::from(true))?;
        }
    }

    match outcome.out_token {
        Some(bytes) => Ok(Some(new_byte_array(&thread, &bytes).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/security/jgss/wrapper/GSSLibStub.inquireContext(J)[J", Any)]
pub async fn inquire_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let p_context = parameters.pop_long()?;
    let receiver = parameters.pop()?;
    let p_mech = read_p_mech(&receiver);
    let gss = state(thread.as_ref())?;
    match ops::inquire_context(&gss, p_mech, p_context) {
        Ok(info) => {
            let vm = thread.vm()?;
            Ok(Some(
                Value::try_new_object_async(vm.garbage_collector(), Reference::from(info.to_vec()))
                    .await?,
            ))
        }
        Err(err) => Err(throw_gss_exception(&thread, err).await),
    }
}
