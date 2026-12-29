//! Native downcall-stub ownership.
//!
//! `HotSpot` returns an address in its code cache from `makeDowncallStub`. Ristretto does not expose
//! its executable-code allocator to Java code, so the `long` returned here is an opaque VM-owned
//! token instead. Keeping the token and its decoded configuration in a per-VM registry gives it
//! the same lifetime semantics as a `HotSpot` runtime stub without relying on pointer width, host
//! endianness, or an architecture-specific executable-memory implementation.

use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_21, JAVA_25};
use ristretto_classloader::{GcObject, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::collections::HashMap;
use std::sync::Arc;

/// Keep synthetic code-cache tokens disjoint from the other opaque handle ranges used by the VM.
const FIRST_DOWNCALL_STUB: i64 = 0x6300_0000_0000_0000;

/// Handles are process-unique, just like real code addresses. Stub storage remains per-VM so that
/// dropping a VM releases all of its outstanding stubs.
static NEXT_DOWNCALL_STUB: AtomicI64 = AtomicI64::new(FIRST_DOWNCALL_STUB);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MethodTypeDescriptor {
    pub(crate) parameters: Vec<String>,
    pub(crate) return_type: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VMStorageDescriptor {
    pub(crate) storage_type: i8,
    pub(crate) segment_mask_or_size: i16,
    pub(crate) index_or_offset: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AbiDescriptor {
    pub(crate) architecture: String,
    pub(crate) input_storage: Vec<Vec<VMStorageDescriptor>>,
    pub(crate) output_storage: Vec<Vec<VMStorageDescriptor>>,
    pub(crate) volatile_storage: Vec<Vec<VMStorageDescriptor>>,
    pub(crate) stack_alignment: i32,
    pub(crate) shadow_space: i32,
    pub(crate) scratch1: VMStorageDescriptor,
    pub(crate) scratch2: VMStorageDescriptor,
    pub(crate) target_addr_storage: Option<VMStorageDescriptor>,
    pub(crate) ret_buf_addr_storage: Option<VMStorageDescriptor>,
    pub(crate) captured_state_storage: Option<VMStorageDescriptor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DowncallStub {
    pub(crate) method_type: MethodTypeDescriptor,
    pub(crate) abi: AbiDescriptor,
    pub(crate) argument_moves: Vec<Option<VMStorageDescriptor>>,
    pub(crate) return_moves: Vec<Option<VMStorageDescriptor>>,
    pub(crate) needs_return_buffer: bool,
    pub(crate) captured_state_mask: i32,
    pub(crate) needs_transition: bool,
}

#[derive(Debug, Default)]
pub(crate) struct DowncallStubs {
    stubs: parking_lot::RwLock<HashMap<i64, DowncallStub>>,
}

impl DowncallStubs {
    /// Inserts a stub and returns its process-unique token. A zero result has the same meaning as
    /// `HotSpot`'s null `RuntimeStub`: allocation failed.
    fn insert(&self, stub: DowncallStub) -> i64 {
        let Ok(handle) =
            NEXT_DOWNCALL_STUB.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1)
            })
        else {
            return 0;
        };

        let mut stubs = self.stubs.write();
        if stubs.try_reserve(1).is_err() {
            return 0;
        }
        stubs.insert(handle, stub);
        handle
    }

    pub(crate) fn get(&self, handle: i64) -> Option<DowncallStub> {
        if handle == 0 {
            return None;
        }
        self.stubs.read().get(&handle).cloned()
    }

    fn remove(&self, handle: i64) -> bool {
        handle != 0 && self.stubs.write().remove(&handle).is_some()
    }
}

pub(crate) fn downcall_stubs<V: VM + ?Sized>(vm: &V) -> Result<Arc<DowncallStubs>> {
    vm.resource_manager().get_or_init(DowncallStubs::default)
}

fn class_name(value: &Value) -> Result<String> {
    let class = value.as_object_ref()?;
    if class.class().name() != "java/lang/Class" {
        return Err(InternalError(
            ["expected java/lang/Class, found ", class.class().name()].concat(),
        ));
    }
    Ok(class.value("name")?.as_string()?)
}

pub(crate) fn decode_method_type(reference: &GcObject) -> Result<MethodTypeDescriptor> {
    let method_type = reference.as_reference()?;
    let method_type = method_type.as_object_ref()?;
    if method_type.class().name() != "java/lang/invoke/MethodType" {
        return Err(InternalError(
            [
                "expected java/lang/invoke/MethodType, found ",
                method_type.class().name(),
            ]
            .concat(),
        ));
    }

    let parameter_types = method_type.value("ptypes")?;
    let (parameter_array_class, parameter_types) = parameter_types.as_class_vec_ref()?;
    if parameter_array_class.name() != "[Ljava/lang/Class;" {
        return Err(InternalError(
            [
                "expected [Ljava/lang/Class;, found ",
                parameter_array_class.name(),
            ]
            .concat(),
        ));
    }
    let parameters = parameter_types
        .iter()
        .map(class_name)
        .collect::<Result<Vec<_>>>()?;
    let return_type = class_name(&method_type.value("rtype")?)?;
    Ok(MethodTypeDescriptor {
        parameters,
        return_type,
    })
}

pub(crate) fn decode_vm_storage(value: &Value) -> Result<Option<VMStorageDescriptor>> {
    if value.is_null() {
        // Since JDK 25 an Object heap base has no native move; its paired offset does.
        return Ok(None);
    }
    let storage = value.as_object_ref()?;
    if storage.class().name() != "jdk/internal/foreign/abi/VMStorage" {
        return Err(InternalError(
            [
                "expected jdk/internal/foreign/abi/VMStorage, found ",
                storage.class().name(),
            ]
            .concat(),
        ));
    }
    Ok(Some(VMStorageDescriptor {
        storage_type: storage.value("type")?.as_i8()?,
        segment_mask_or_size: storage.value("segmentMaskOrSize")?.as_i16()?,
        index_or_offset: storage.value("indexOrOffset")?.as_i32()?,
    }))
}

pub(crate) fn decode_vm_storages(reference: &GcObject) -> Result<Vec<Option<VMStorageDescriptor>>> {
    let storages = reference.as_reference()?;
    let (storage_array_class, storages) = storages.as_class_vec_ref()?;
    if storage_array_class.name() != "[Ljdk/internal/foreign/abi/VMStorage;" {
        return Err(InternalError(
            [
                "expected [Ljdk/internal/foreign/abi/VMStorage;, found ",
                storage_array_class.name(),
            ]
            .concat(),
        ));
    }
    storages
        .iter()
        .map(decode_vm_storage)
        .collect::<Result<Vec<_>>>()
}

fn decode_required_vm_storage(value: &Value) -> Result<VMStorageDescriptor> {
    decode_vm_storage(value)?.ok_or_else(|| {
        InternalError("ABI descriptor cannot contain null VMStorage values".to_string())
    })
}

fn decode_vm_storage_matrix(value: &Value) -> Result<Vec<Vec<VMStorageDescriptor>>> {
    let (matrix_class, storage_arrays) = value.as_class_vec_ref()?;
    if matrix_class.name() != "[[Ljdk/internal/foreign/abi/VMStorage;" {
        return Err(InternalError(
            [
                "expected [[Ljdk/internal/foreign/abi/VMStorage;, found ",
                matrix_class.name(),
            ]
            .concat(),
        ));
    }
    storage_arrays
        .iter()
        .map(|storage_array| {
            let (storage_array_class, storages) = storage_array.as_class_vec_ref()?;
            if storage_array_class.name() != "[Ljdk/internal/foreign/abi/VMStorage;" {
                return Err(InternalError(
                    [
                        "expected [Ljdk/internal/foreign/abi/VMStorage;, found ",
                        storage_array_class.name(),
                    ]
                    .concat(),
                ));
            }
            storages
                .iter()
                .map(decode_required_vm_storage)
                .collect::<Result<Vec<_>>>()
        })
        .collect()
}

pub(crate) fn decode_abi(reference: &GcObject) -> Result<AbiDescriptor> {
    let (
        architecture,
        input_storage,
        output_storage,
        volatile_storage,
        stack_alignment,
        shadow_space,
        scratch1,
        scratch2,
        target_addr_storage,
        ret_buf_addr_storage,
        captured_state_storage,
    ) = {
        let abi = reference.as_reference()?;
        let abi = abi.as_object_ref()?;
        if abi.class().name() != "jdk/internal/foreign/abi/ABIDescriptor" {
            return Err(InternalError(
                [
                    "expected jdk/internal/foreign/abi/ABIDescriptor, found ",
                    abi.class().name(),
                ]
                .concat(),
            ));
        }
        (
            abi.value("arch")?,
            abi.value("inputStorage")?,
            abi.value("outputStorage")?,
            abi.value("volatileStorage")?,
            abi.value("stackAlignment")?.as_i32()?,
            abi.value("shadowSpace")?.as_i32()?,
            abi.value("scratch1")?,
            abi.value("scratch2")?,
            abi.value("targetAddrStorage").ok(),
            abi.value("retBufAddrStorage").ok(),
            abi.value("capturedStateStorage").ok(),
        )
    };

    Ok(AbiDescriptor {
        architecture: architecture.as_object_ref()?.class().name().to_string(),
        input_storage: decode_vm_storage_matrix(&input_storage)?,
        output_storage: decode_vm_storage_matrix(&output_storage)?,
        volatile_storage: decode_vm_storage_matrix(&volatile_storage)?,
        stack_alignment,
        shadow_space,
        scratch1: decode_required_vm_storage(&scratch1)?,
        scratch2: decode_required_vm_storage(&scratch2)?,
        target_addr_storage: target_addr_storage
            .as_ref()
            .map(decode_vm_storage)
            .transpose()?
            .flatten(),
        ret_buf_addr_storage: ret_buf_addr_storage
            .as_ref()
            .map(decode_vm_storage)
            .transpose()?
            .flatten(),
        captured_state_storage: captured_state_storage
            .as_ref()
            .map(decode_vm_storage)
            .transpose()?
            .flatten(),
    })
}

pub(crate) fn validate_stub(stub: &DowncallStub, java_major_version: u16) -> Result<()> {
    if stub.method_type.parameters.len() != stub.argument_moves.len() {
        return Err(InternalError(format!(
            "downcall method type has {} parameters but {} argument moves",
            stub.method_type.parameters.len(),
            stub.argument_moves.len()
        )));
    }

    for (index, (parameter, argument_move)) in stub
        .method_type
        .parameters
        .iter()
        .zip(&stub.argument_moves)
        .enumerate()
    {
        if argument_move.is_none() {
            // Since JDK 25 (`Linker.Option.critical(true)`), heap-access address parameters are
            // passed as `(Object base, long offset)` pairs where `base` carries the destination
            // `VMStorage` and the paired `long` offset carries `null`.
            let valid_jdk25_heap_pair = java_major_version >= JAVA_25.java()
                && ((parameter == "long"
                    && index > 0
                    && stub
                        .method_type
                        .parameters
                        .get(index - 1)
                        .is_some_and(|prev| prev == "java.lang.Object"))
                    || parameter == "java.lang.Object");
            if !valid_jdk25_heap_pair {
                return Err(InternalError(format!(
                    "missing VMStorage for downcall parameter {index} of type {parameter}"
                )));
            }
        }
    }

    if stub.return_moves.iter().any(Option::is_none) {
        return Err(InternalError(
            "downcall return moves cannot contain null VMStorage values".to_string(),
        ));
    }

    // NativeEntryPoint.make performs this assertion in Java. Keep the invariant at the VM
    // boundary as well so a directly-invoked intrinsic cannot create an unusable stub.
    if (stub.return_moves.len() > 1) != stub.needs_return_buffer {
        return Err(InternalError(
            "multiple-register return and return-buffer flag disagree".to_string(),
        ));
    }
    Ok(())
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/NativeEntryPoint.freeDowncallStub0(J)Z",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn free_downcall_stub_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let downcall_stub = parameters.pop_long()?;
    let vm = thread.vm()?;
    let removed = downcall_stubs(vm.as_ref())?.remove(downcall_stub);
    Ok(Some(Value::from(removed)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/NativeEntryPoint.makeDowncallStub(Ljava/lang/invoke/MethodType;Ljdk/internal/foreign/abi/ABIDescriptor;[Ljdk/internal/foreign/abi/VMStorage;[Ljdk/internal/foreign/abi/VMStorage;ZIZ)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn make_downcall_stub<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let needs_transition = parameters.pop_bool()?;
    let captured_state_mask = parameters.pop_int()?;
    let needs_return_buffer = parameters.pop_bool()?;
    let encoded_return_moves = parameters.pop_reference()?;
    let encoded_argument_moves = parameters.pop_reference()?;
    let abi = parameters.pop_reference()?;
    let method_type = parameters.pop_reference()?;

    let method_type = method_type
        .as_ref()
        .ok_or_else(|| InternalError("downcall method type cannot be null".to_string()))?;
    let abi = abi
        .as_ref()
        .ok_or_else(|| InternalError("downcall ABI descriptor cannot be null".to_string()))?;
    let encoded_argument_moves = encoded_argument_moves
        .as_ref()
        .ok_or_else(|| InternalError("downcall argument moves cannot be null".to_string()))?;
    let encoded_return_moves = encoded_return_moves
        .as_ref()
        .ok_or_else(|| InternalError("downcall return moves cannot be null".to_string()))?;

    let stub = DowncallStub {
        method_type: decode_method_type(method_type)?,
        abi: decode_abi(abi)?,
        argument_moves: decode_vm_storages(encoded_argument_moves)?,
        return_moves: decode_vm_storages(encoded_return_moves)?,
        needs_return_buffer,
        captured_state_mask,
        needs_transition,
    };
    let vm = thread.vm()?;
    validate_stub(&stub, vm.java_major_version())?;
    let handle = downcall_stubs(vm.as_ref())?.insert(stub);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "jdk/internal/foreign/abi/NativeEntryPoint.registerNatives()V",
    GreaterThanOrEqual(JAVA_21)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    // Intrinsics are registered in Ristretto's method registry before class initialization.
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::{Object, Reference};
    use ristretto_types::JavaObject;

    async fn method_type<T: Thread + 'static>(
        thread: &Arc<T>,
        parameters: &[&str],
        return_type: &str,
    ) -> Result<Value> {
        let vm = thread.vm()?;
        let mut decoded_parameters = Vec::with_capacity(parameters.len());
        for parameter in parameters {
            let parameter = thread.class(parameter).await?.to_object(thread).await?;
            decoded_parameters.push(parameter);
        }
        let return_type = thread.class(return_type).await?.to_object(thread).await?;

        let class_array = thread.class("[Ljava/lang/Class;").await?;
        let parameter_types = Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((class_array, decoded_parameters))?,
        );
        let mut method_type = Object::new(thread.class("java/lang/invoke/MethodType").await?)?;
        method_type.set_value("ptypes", parameter_types)?;
        method_type.set_value("rtype", return_type)?;
        Ok(Value::from_object(vm.garbage_collector(), method_type))
    }

    async fn vm_storage<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
        let vm = thread.vm()?;
        let mut storage = Object::new(thread.class("jdk/internal/foreign/abi/VMStorage").await?)?;
        storage.set_value("type", Value::Int(0))?;
        storage.set_value("segmentMaskOrSize", Value::Int(15))?;
        storage.set_value("indexOrOffset", Value::Int(7))?;
        Ok(Value::from_object(vm.garbage_collector(), storage))
    }

    async fn vm_storage_array<T: Thread + 'static>(
        thread: &Arc<T>,
        storages: Vec<Value>,
    ) -> Result<Value> {
        let vm = thread.vm()?;
        let array_class = thread
            .class("[Ljdk/internal/foreign/abi/VMStorage;")
            .await?;
        Ok(Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((array_class, storages))?,
        ))
    }

    async fn vm_storage_matrix<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
        let vm = thread.vm()?;
        let empty = vm_storage_array(thread, Vec::new()).await?;
        let matrix_class = thread
            .class("[[Ljdk/internal/foreign/abi/VMStorage;")
            .await?;
        Ok(Value::new_object(
            vm.garbage_collector(),
            Reference::try_from((matrix_class, vec![empty.clone(), empty.clone(), empty]))?,
        ))
    }

    async fn abi_descriptor<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
        let vm = thread.vm()?;
        let architecture = Object::new(thread.class("java/lang/Object").await?)?;
        let architecture = Value::from_object(vm.garbage_collector(), architecture);
        let mut abi = Object::new(
            thread
                .class("jdk/internal/foreign/abi/ABIDescriptor")
                .await?,
        )?;
        abi.set_value("arch", architecture)?;
        abi.set_value("inputStorage", vm_storage_matrix(thread).await?)?;
        abi.set_value("outputStorage", vm_storage_matrix(thread).await?)?;
        abi.set_value("volatileStorage", vm_storage_matrix(thread).await?)?;
        abi.set_value("stackAlignment", Value::Int(16))?;
        abi.set_value("shadowSpace", Value::Int(0))?;
        abi.set_value("scratch1", vm_storage(thread).await?)?;
        abi.set_value("scratch2", vm_storage(thread).await?)?;
        Ok(Value::from_object(vm.garbage_collector(), abi))
    }

    fn decoded_abi_descriptor() -> AbiDescriptor {
        let storage = VMStorageDescriptor {
            storage_type: 0,
            segment_mask_or_size: 15,
            index_or_offset: 7,
        };
        AbiDescriptor {
            architecture: "test/Architecture".to_string(),
            input_storage: Vec::new(),
            output_storage: Vec::new(),
            volatile_storage: Vec::new(),
            stack_alignment: 16,
            shadow_space: 0,
            scratch1: storage,
            scratch2: storage,
            target_addr_storage: None,
            ret_buf_addr_storage: None,
            captured_state_storage: None,
        }
    }

    async fn minimal_stub_parameters<T: Thread + 'static>(thread: &Arc<T>) -> Result<Parameters> {
        Ok(Parameters::new(vec![
            method_type(thread, &["long"], "void").await?,
            abi_descriptor(thread).await?,
            vm_storage_array(thread, vec![vm_storage(thread).await?]).await?,
            vm_storage_array(thread, Vec::new()).await?,
            Value::from(false),
            Value::Int(0),
            Value::from(false),
        ]))
    }

    #[tokio::test]
    async fn test_make_and_free_downcall_stub() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let parameters = minimal_stub_parameters(&thread).await?;
        let handle = make_downcall_stub(Arc::clone(&thread), parameters)?
            .expect("handle")
            .as_i64()?;
        assert_ne!(handle, 0);

        let result = free_downcall_stub_0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Long(handle)]),
        )?;
        assert_eq!(result, Some(Value::from(true)));

        let result = free_downcall_stub_0(thread, Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_free_zero_or_unknown_downcall_stub() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        for handle in [0, i64::MIN, i64::MAX] {
            let result = free_downcall_stub_0(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Long(handle)]),
            )?;
            assert_eq!(result, Some(Value::from(false)));
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_downcall_stub_handles_are_unique() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let first_parameters = minimal_stub_parameters(&thread).await?;
        let second_parameters = minimal_stub_parameters(&thread).await?;
        let first = make_downcall_stub(Arc::clone(&thread), first_parameters)?
            .expect("first")
            .as_i64()?;
        let second = make_downcall_stub(thread, second_parameters)?
            .expect("second")
            .as_i64()?;
        assert_ne!(first, second);
        assert_ne!(first, 0);
        assert_ne!(second, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_downcall_stub_ownership_is_per_vm() -> Result<()> {
        let (_first_vm, first_thread) = crate::test::thread().await?;
        let (_second_vm, second_thread) = crate::test::thread().await?;
        let parameters = minimal_stub_parameters(&first_thread).await?;
        let handle = make_downcall_stub(Arc::clone(&first_thread), parameters)?
            .expect("handle")
            .as_i64()?;

        let result =
            free_downcall_stub_0(second_thread, Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(result, Some(Value::from(false)));

        let result =
            free_downcall_stub_0(first_thread, Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_make_downcall_stub_decodes_configuration() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let method_type = method_type(&thread, &["long"], "void").await?;
        let argument_moves = vm_storage_array(&thread, vec![vm_storage(&thread).await?]).await?;
        let return_moves = vm_storage_array(&thread, Vec::new()).await?;

        let parameters = Parameters::new(vec![
            method_type,
            abi_descriptor(&thread).await?,
            argument_moves,
            return_moves,
            Value::from(false),
            Value::Int(4),
            Value::from(true),
        ]);
        let handle = make_downcall_stub(Arc::clone(&thread), parameters)?
            .expect("handle")
            .as_i64()?;

        let registry = downcall_stubs(vm.as_ref())?;
        let stubs = registry.stubs.read();
        let stub = stubs
            .get(&handle)
            .ok_or_else(|| InternalError("missing downcall stub".to_string()))?;
        assert_eq!(
            stub.method_type,
            MethodTypeDescriptor {
                parameters: vec!["long".to_string()],
                return_type: "void".to_string(),
            }
        );
        assert_eq!(
            stub.argument_moves,
            vec![Some(VMStorageDescriptor {
                storage_type: 0,
                segment_mask_or_size: 15,
                index_or_offset: 7,
            })]
        );
        assert_eq!(stub.return_moves, Vec::new());
        assert_eq!(stub.abi.stack_alignment, 16);
        assert_eq!(stub.abi.shadow_space, 0);
        assert_eq!(stub.abi.input_storage, vec![Vec::new(); 3]);
        assert_eq!(stub.abi.output_storage, vec![Vec::new(); 3]);
        assert_eq!(stub.abi.volatile_storage, vec![Vec::new(); 3]);
        assert_eq!(stub.captured_state_mask, 4);
        assert!(stub.needs_transition);
        Ok(())
    }

    #[test]
    fn test_validate_stub_return_buffer_invariant() {
        let storage = VMStorageDescriptor {
            storage_type: 0,
            segment_mask_or_size: 15,
            index_or_offset: 7,
        };
        let stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: Vec::new(),
                return_type: "void".to_string(),
            },
            abi: decoded_abi_descriptor(),
            argument_moves: Vec::new(),
            return_moves: vec![Some(storage), Some(storage)],
            needs_return_buffer: false,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert!(validate_stub(&stub, JAVA_25.java()).is_err());

        let stub = DowncallStub {
            needs_return_buffer: true,
            ..stub
        };
        assert!(validate_stub(&stub, JAVA_25.java()).is_ok());
    }

    #[test]
    fn test_validate_stub_null_storage_rules() {
        let stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["java.lang.Object".to_string()],
                return_type: "void".to_string(),
            },
            abi: decoded_abi_descriptor(),
            argument_moves: vec![None],
            return_moves: Vec::new(),
            needs_return_buffer: false,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert!(validate_stub(&stub, JAVA_21.java()).is_err());
        assert!(validate_stub(&stub, JAVA_25.java()).is_ok());

        let stub = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: Vec::new(),
                return_type: "long".to_string(),
            },
            argument_moves: Vec::new(),
            return_moves: vec![None],
            ..stub
        };
        assert!(validate_stub(&stub, JAVA_25.java()).is_err());
    }

    #[tokio::test]
    async fn test_make_downcall_stub_rejects_null_metadata() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let parameters = Parameters::new(vec![
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::Object(None),
            Value::from(false),
            Value::Int(0),
            Value::from(false),
        ]);
        let error =
            make_downcall_stub(thread, parameters).expect_err("null metadata must be rejected");
        assert!(error.to_string().contains("method type cannot be null"));
        Ok(())
    }

    #[tokio::test]
    async fn test_nullable_argument_moves_are_jdk_25_only() -> Result<()> {
        let (_java21_vm, java21_thread) = crate::test::java21_thread().await?;
        let java21_parameters = Parameters::new(vec![
            method_type(&java21_thread, &["java/lang/Object"], "void").await?,
            abi_descriptor(&java21_thread).await?,
            vm_storage_array(&java21_thread, vec![Value::Object(None)]).await?,
            vm_storage_array(&java21_thread, Vec::new()).await?,
            Value::from(false),
            Value::Int(0),
            Value::from(false),
        ]);
        assert!(make_downcall_stub(java21_thread, java21_parameters).is_err());

        let (_java25_vm, java25_thread) = crate::test::java25_thread().await?;
        let java25_parameters = Parameters::new(vec![
            method_type(&java25_thread, &["java/lang/Object"], "void").await?,
            abi_descriptor(&java25_thread).await?,
            vm_storage_array(&java25_thread, vec![Value::Object(None)]).await?,
            vm_storage_array(&java25_thread, Vec::new()).await?,
            Value::from(false),
            Value::Int(0),
            Value::from(false),
        ]);
        let handle = make_downcall_stub(java25_thread, java25_parameters)?
            .expect("handle")
            .as_i64()?;
        assert_ne!(handle, 0);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_decode_and_validation_error_paths() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let plain = Value::from_object(gc, Object::new(thread.class("java/lang/Object").await?)?);
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let obj_arr = Value::new_object(gc, Reference::try_from((obj_arr_cls, vec![]))?);

        // DowncallStubs::get(0) is None; class_name / decode_* reject wrong class types.
        assert!(downcall_stubs(vm.as_ref())?.get(0).is_none());
        assert!(class_name(&plain).is_err());
        let Value::Object(Some(plain_gc)) = &plain else {
            return Err(InternalError("expected object".to_string()));
        };
        assert!(decode_method_type(plain_gc).is_err());
        assert!(decode_vm_storage(&plain).is_err());
        assert!(decode_required_vm_storage(&Value::Object(None)).is_err());
        assert!(decode_abi(plain_gc).is_err());

        let Value::Object(Some(obj_arr_gc)) = &obj_arr else {
            return Err(InternalError("expected array".to_string()));
        };
        assert!(decode_vm_storages(obj_arr_gc).is_err());
        assert!(decode_vm_storage_matrix(&obj_arr).is_err());

        // MethodType with wrong ptypes array type.
        let mut bad_mt = Object::new(thread.class("java/lang/invoke/MethodType").await?)?;
        bad_mt.set_value("ptypes", obj_arr.clone())?;
        let bad_mt_val = Value::from_object(gc, bad_mt);
        let Value::Object(Some(bad_mt_gc)) = &bad_mt_val else {
            return Err(InternalError("expected mt".to_string()));
        };
        assert!(decode_method_type(bad_mt_gc).is_err());

        // Matrix with wrong inner row class.
        let matrix_cls = thread
            .class("[[Ljdk/internal/foreign/abi/VMStorage;")
            .await?;
        let bad_matrix = Value::new_object(gc, Reference::try_from((matrix_cls, vec![obj_arr]))?);
        assert!(decode_vm_storage_matrix(&bad_matrix).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_validate_stub_mismatch_heap_pair_and_null_args() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let s = VMStorageDescriptor {
            storage_type: 0,
            segment_mask_or_size: 8,
            index_or_offset: 0,
        };
        let len_mismatch = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["int".to_string()],
                return_type: "void".to_string(),
            },
            abi: decoded_abi_descriptor(),
            argument_moves: vec![],
            return_moves: vec![],
            needs_return_buffer: false,
            captured_state_mask: 0,
            needs_transition: false,
        };
        assert!(validate_stub(&len_mismatch, JAVA_25.java()).is_err());

        let valid_pair = DowncallStub {
            method_type: MethodTypeDescriptor {
                parameters: vec!["java.lang.Object".to_string(), "long".to_string()],
                return_type: "void".to_string(),
            },
            argument_moves: vec![Some(s), None],
            ..len_mismatch
        };
        assert!(validate_stub(&valid_pair, JAVA_25.java()).is_ok());
        assert!(validate_stub(&valid_pair, JAVA_21.java()).is_err());

        let mt = method_type(&thread, &[], "void").await?;
        let abi = abi_descriptor(&thread).await?;
        let empty_moves = vm_storage_array(&thread, Vec::new()).await?;
        for (a, b, c) in [
            (
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ),
            (abi.clone(), Value::Object(None), Value::Object(None)),
            (abi, empty_moves, Value::Object(None)),
        ] {
            assert!(
                make_downcall_stub(
                    Arc::clone(&thread),
                    Parameters::new(vec![
                        mt.clone(),
                        a,
                        b,
                        c,
                        Value::from(false),
                        Value::Int(0),
                        Value::from(false),
                    ]),
                )
                .is_err()
            );
        }
        Ok(())
    }
}
