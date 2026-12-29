use crate::jdk::internal::foreign::abi::native_call::{UpcallStubSpec, create_upcall_linker_stub};
use crate::jdk::internal::foreign::abi::nativeentrypoint::{
    decode_method_type, decode_vm_storages,
};
use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "jdk/internal/foreign/abi/UpcallLinker.makeUpcallStub(Ljava/lang/invoke/MethodHandle;Ljdk/internal/foreign/abi/ABIDescriptor;Ljdk/internal/foreign/abi/UpcallLinker$CallRegs;ZJ)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn make_upcall_stub<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let return_buffer_size_raw = parameters.pop_long()?;
    let needs_return_buffer = parameters.pop_bool()?;
    let call_regs_ref = parameters.pop_reference()?;
    let abi_ref = parameters.pop_reference()?;
    let target_mh_ref = parameters.pop_reference()?;

    let target_mh_obj = target_mh_ref
        .ok_or_else(|| InternalError("upcall target MethodHandle cannot be null".to_string()))?;
    let abi_obj =
        abi_ref.ok_or_else(|| InternalError("upcall ABIDescriptor cannot be null".to_string()))?;
    let call_regs_obj =
        call_regs_ref.ok_or_else(|| InternalError("upcall CallRegs cannot be null".to_string()))?;

    let target_type_val = target_mh_obj.as_object_view()?.value("type")?;
    let Value::Object(Some(target_type_gc)) = target_type_val else {
        return Err(InternalError(
            "upcall target MethodHandle has null MethodType".to_string(),
        ));
    };
    let target_type = decode_method_type(&target_type_gc)?;

    let (arg_regs_val, ret_regs_val) = {
        let call_regs = call_regs_obj.as_object_view()?;
        (call_regs.value("argRegs")?, call_regs.value("retRegs")?)
    };
    let Value::Object(Some(arg_regs_gc)) = arg_regs_val else {
        return Err(InternalError("upcall CallRegs.argRegs is null".to_string()));
    };
    let Value::Object(Some(ret_regs_gc)) = ret_regs_val else {
        return Err(InternalError("upcall CallRegs.retRegs is null".to_string()));
    };
    let arg_regs = decode_vm_storages(&arg_regs_gc)?
        .into_iter()
        .map(|opt| opt.ok_or_else(|| InternalError("null VMStorage in argRegs".to_string())))
        .collect::<Result<Vec<_>>>()?;
    let ret_regs = decode_vm_storages(&ret_regs_gc)?
        .into_iter()
        .map(|opt| opt.ok_or_else(|| InternalError("null VMStorage in retRegs".to_string())))
        .collect::<Result<Vec<_>>>()?;

    let return_buffer_size = usize::try_from(return_buffer_size_raw.max(0))?;
    let stub_addr = create_upcall_linker_stub(
        &thread,
        UpcallStubSpec {
            target_mh: Value::Object(Some(target_mh_obj)),
            target_type,
            arg_regs,
            ret_regs,
            shadow_space: usize::try_from(
                abi_obj.as_object_view()?.value("shadowSpace")?.as_i32()?,
            )?,
            needs_return_buffer,
            return_buffer_size,
        },
    )?;
    Ok(Some(Value::Long(stub_addr)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/UpcallLinker.registerNatives()V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_make_upcall_stub_rejects_null_metadata() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = make_upcall_stub(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::from(false),
                Value::Long(0),
            ]),
        );
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_make_upcall_stub_validation_and_allocation() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::{JavaObject, VM};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let class_arr = thread.class("[Ljava/lang/Class;").await?;
        let void_cls = thread.class("void").await?.to_object(&thread).await?;

        let mut mt = Object::new(thread.class("java/lang/invoke/MethodType").await?)?;
        mt.set_value(
            "ptypes",
            Value::new_object(gc, Reference::try_from((class_arr, vec![]))?),
        )?;
        mt.set_value("rtype", void_cls)?;
        let mut valid_mh = Object::new(thread.class("java/lang/invoke/MethodHandle").await?)?;
        valid_mh.set_value("type", Value::from_object(gc, mt))?;
        let mh_val = Value::from_object(gc, valid_mh);

        let mut null_mt_mh = Object::new(thread.class("java/lang/invoke/MethodHandle").await?)?;
        null_mt_mh.set_value("type", Value::Object(None))?;
        let null_mt_val = Value::from_object(gc, null_mt_mh);

        let mut abi = Object::new(
            thread
                .class("jdk/internal/foreign/abi/ABIDescriptor")
                .await?,
        )?;
        abi.set_value("shadowSpace", Value::Int(0))?;
        let abi_val = Value::from_object(gc, abi);

        let vms_arr_cls = thread
            .class("[Ljdk/internal/foreign/abi/VMStorage;")
            .await?;
        let empty_vms = Value::new_object(gc, Reference::try_from((vms_arr_cls.clone(), vec![]))?);
        let null_elem_vms = Value::new_object(
            gc,
            Reference::try_from((vms_arr_cls, vec![Value::Object(None)]))?,
        );
        let cr_cls = thread
            .class("jdk/internal/foreign/abi/UpcallLinker$CallRegs")
            .await?;
        let mk_cr = |arg_regs: Value, ret_regs: Value| -> Result<Value> {
            let mut cr = Object::new(cr_cls.clone())?;
            cr.set_value("argRegs", arg_regs)?;
            cr.set_value("retRegs", ret_regs)?;
            Ok(Value::from_object(gc, cr))
        };

        let call = |mh: Value, abi_v: Value, cr_v: Value| {
            make_upcall_stub(
                thread.clone(),
                Parameters::new(vec![mh, abi_v, cr_v, Value::from(false), Value::Long(0)]),
            )
        };
        assert!(call(mh_val.clone(), Value::Object(None), Value::Object(None)).is_err());
        assert!(call(mh_val.clone(), abi_val.clone(), Value::Object(None)).is_err());
        assert!(
            call(
                null_mt_val,
                abi_val.clone(),
                mk_cr(empty_vms.clone(), empty_vms.clone())?
            )
            .is_err()
        );
        assert!(
            call(
                mh_val.clone(),
                abi_val.clone(),
                mk_cr(Value::Object(None), empty_vms.clone())?
            )
            .is_err()
        );
        assert!(
            call(
                mh_val.clone(),
                abi_val.clone(),
                mk_cr(empty_vms.clone(), Value::Object(None))?
            )
            .is_err()
        );
        assert!(
            call(
                mh_val.clone(),
                abi_val.clone(),
                mk_cr(null_elem_vms.clone(), empty_vms.clone())?
            )
            .is_err()
        );
        assert!(
            call(
                mh_val.clone(),
                abi_val.clone(),
                mk_cr(empty_vms.clone(), null_elem_vms)?
            )
            .is_err()
        );

        if crate::native_library::FFM_SUPPORTED {
            let addr = call(mh_val, abi_val, mk_cr(empty_vms.clone(), empty_vms)?)?
                .expect("upcall stub")
                .as_i64()?;
            assert_ne!(addr, 0);
            crate::jdk::internal::foreign::abi::native_call::free_upcall_stub(vm.as_ref(), addr);
        } else {
            assert_eq!(
                call(mh_val, abi_val, mk_cr(empty_vms.clone(), empty_vms)?)?,
                Some(Value::Long(0))
            );
        }
        Ok(())
    }
}
