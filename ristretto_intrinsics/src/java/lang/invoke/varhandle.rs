mod adaptation;
mod byte_array_view;
mod dispatch;
mod mode;
#[cfg(test)]
mod tests;

use crate::bounds;
use crate::java::lang::class::get_class_name;
use adaptation::{
    adapt_operands, adapt_value, has_subword_operand, same_erasure, same_parameter_erasure,
    signature, wrapper,
};
use byte_array_view::dispatch_byte_array_view;
use dispatch::{dispatch_array, dispatch_field_instance, dispatch_field_static};
use mode::{
    AccessMode, VarHandleStorage, cached_access_handle, cached_access_mode_type,
    classify_var_handle, lazy_initializing_target, values_equal,
};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::{async_method, intrinsic_method};
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError::WrongMethodTypeException;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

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
