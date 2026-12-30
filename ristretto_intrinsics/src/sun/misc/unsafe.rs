use crate::foreign_memory;
use crate::jdk;
pub use crate::jdk::internal::misc::r#unsafe::unpark_fast;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result};
use ristretto_types::{Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/misc/Unsafe.addressSize()I", LessThanOrEqual(JAVA_8))]
pub fn address_size<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::address_size_0(thread, parameters)
}

pub use jdk::internal::misc::r#unsafe::allocate_instance_fast;

#[intrinsic_method(
    "sun/misc/Unsafe.allocateInstance(Ljava/lang/Class;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8),
    fast_sync = allocate_instance_fast
)]
pub async fn allocate_instance<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::allocate_instance(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.allocateMemory(J)J", LessThanOrEqual(JAVA_8))]
pub fn allocate_memory<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::allocate_memory_0(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.arrayBaseOffset(Ljava/lang/Class;)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn array_base_offset<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::array_base_offset_0(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.arrayIndexScale(Ljava/lang/Class;)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn array_index_scale<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::array_index_scale_0(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.compareAndSwapInt(Ljava/lang/Object;JII)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn compare_and_swap_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::compare_and_set_int(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.compareAndSwapLong(Ljava/lang/Object;JJJ)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn compare_and_swap_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::compare_and_set_long(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.compareAndSwapObject(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn compare_and_swap_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::compare_and_set_reference(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.copyMemory(Ljava/lang/Object;JLjava/lang/Object;JJ)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn copy_memory<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::copy_memory_0(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.defineAnonymousClass(Ljava/lang/Class;[B[Ljava/lang/Object;)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_anonymous_class<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::define_anonymous_class_0(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.defineClass(Ljava/lang/String;[BIILjava/lang/ClassLoader;Ljava/security/ProtectionDomain;)Ljava/lang/Class;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn define_class<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::define_class_0(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.ensureClassInitialized(Ljava/lang/Class;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn ensure_class_initialized<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::ensure_class_initialized_0(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.freeMemory(J)V", LessThanOrEqual(JAVA_8))]
pub fn free_memory<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::free_memory_0(thread, parameters)
}

#[intrinsic_method("sun/misc/Unsafe.fullFence()V", LessThanOrEqual(JAVA_8))]
pub fn full_fence<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::full_fence(thread, parameters)
}

#[intrinsic_method("sun/misc/Unsafe.getAddress(J)J", LessThanOrEqual(JAVA_8))]
pub fn get_address<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Long(
        foreign_memory::read_i64(vm.native_memory(), address)?.unwrap_or_default(),
    )))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getBoolean(Ljava/lang/Object;J)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_boolean<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_boolean(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getBooleanVolatile(Ljava/lang/Object;J)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_boolean_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_boolean_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getByte(J)B", LessThanOrEqual(JAVA_8))]
pub fn get_byte_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Int(i32::from(
        foreign_memory::read_i8(vm.native_memory(), address)?.unwrap_or_default(),
    ))))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getByte(Ljava/lang/Object;J)B",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_byte_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_byte(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getByteVolatile(Ljava/lang/Object;J)B",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_byte_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_byte_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getChar(J)C", LessThanOrEqual(JAVA_8))]
pub fn get_char_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    let value = foreign_memory::read_i16(vm.native_memory(), address)?.unwrap_or_default();
    Ok(Some(Value::Int(i32::from(value.cast_unsigned()))))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getChar(Ljava/lang/Object;J)C",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_char_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_char(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getCharVolatile(Ljava/lang/Object;J)C",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_char_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_char_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getDouble(J)D", LessThanOrEqual(JAVA_8))]
pub fn get_double_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Double(
        foreign_memory::read_f64(vm.native_memory(), address)?.unwrap_or_default(),
    )))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getDouble(Ljava/lang/Object;J)D",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_double_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_double(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getDoubleVolatile(Ljava/lang/Object;J)D",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_double_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_double_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getFloat(J)F", LessThanOrEqual(JAVA_8))]
pub fn get_float_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Float(
        foreign_memory::read_f32(vm.native_memory(), address)?.unwrap_or_default(),
    )))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getFloat(Ljava/lang/Object;J)F",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_float_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_float(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getFloatVolatile(Ljava/lang/Object;J)F",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_float_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_float_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getInt(J)I", LessThanOrEqual(JAVA_8))]
pub fn get_int_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Int(
        foreign_memory::read_i32(vm.native_memory(), address)?.unwrap_or_default(),
    )))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getInt(Ljava/lang/Object;J)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_int_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_int(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getIntVolatile(Ljava/lang/Object;J)I",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_int_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_int_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getLoadAverage([DI)I", LessThanOrEqual(JAVA_8))]
pub fn get_load_average<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_load_average_0(thread, parameters)
}

#[intrinsic_method("sun/misc/Unsafe.getLong(J)J", LessThanOrEqual(JAVA_8))]
pub fn get_long_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Long(
        foreign_memory::read_i64(vm.native_memory(), address)?.unwrap_or_default(),
    )))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getLong(Ljava/lang/Object;J)J",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_long_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_long(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getLongVolatile(Ljava/lang/Object;J)J",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_long_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_long_volatile(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getObject(Ljava/lang/Object;J)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_reference(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getObjectVolatile(Ljava/lang/Object;J)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_object_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_reference_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.getShort(J)S", LessThanOrEqual(JAVA_8))]
pub fn get_short_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Int(i32::from(
        foreign_memory::read_i16(vm.native_memory(), address)?.unwrap_or_default(),
    ))))
}

#[intrinsic_method(
    "sun/misc/Unsafe.getShort(Ljava/lang/Object;J)S",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_short_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_short(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.getShortVolatile(Ljava/lang/Object;J)S",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_short_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::get_short_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.loadFence()V", LessThanOrEqual(JAVA_8))]
pub fn load_fence<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::load_fence(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.monitorEnter(Ljava/lang/Object;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn monitor_enter<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(ristretto_types::JavaError::NullPointerException(None).into());
    };
    let monitor_id = crate::get_monitor_id(&reference);
    if let Some(id) = monitor_id {
        let vm = thread.vm()?;
        let monitor = vm.monitor_registry().monitor(id);
        let logical_id = thread.logical_thread_id();
        loop {
            reference.inflate_monitor_async().await;
            monitor.acquire(logical_id).await?;
            if reference.try_inflate_monitor_sync() {
                break;
            }
            let _ = monitor.release(logical_id);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.monitorExit(Ljava/lang/Object;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn monitor_exit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(ristretto_types::JavaError::NullPointerException(None).into());
    };
    let monitor_id = crate::get_monitor_id(&reference);
    if let Some(id) = monitor_id {
        let vm = thread.vm()?;
        let monitor = vm.monitor_registry().monitor(id);
        monitor.release(thread.logical_thread_id())?;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.objectFieldOffset(Ljava/lang/reflect/Field;)J",
    LessThanOrEqual(JAVA_8)
)]
pub async fn object_field_offset<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::object_field_offset_0(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.pageSize()I", LessThanOrEqual(JAVA_8))]
pub fn page_size<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::page_size(thread, parameters)
}

#[intrinsic_method("sun/misc/Unsafe.park(ZJ)V", LessThanOrEqual(JAVA_8))]
pub async fn park<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::park(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putAddress(JJ)V", LessThanOrEqual(JAVA_8))]
pub fn put_address<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    foreign_memory::write_i64(vm.native_memory(), address, value)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putBoolean(Ljava/lang/Object;JZ)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_boolean<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_boolean(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putBooleanVolatile(Ljava/lang/Object;JZ)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_boolean_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_boolean_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putByte(JB)V", LessThanOrEqual(JAVA_8))]
pub fn put_byte_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[expect(clippy::cast_possible_truncation)]
    foreign_memory::write_i8(vm.native_memory(), address, value as i8)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putByte(Ljava/lang/Object;JB)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_byte_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_byte(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putByteVolatile(Ljava/lang/Object;JB)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_byte_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_byte_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putChar(JC)V", LessThanOrEqual(JAVA_8))]
pub fn put_char_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[expect(clippy::cast_possible_truncation)]
    foreign_memory::write_i16(vm.native_memory(), address, value as i16)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putChar(Ljava/lang/Object;JC)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_char_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_char(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putCharVolatile(Ljava/lang/Object;JC)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_char_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_char_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putDouble(JD)V", LessThanOrEqual(JAVA_8))]
pub fn put_double_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_double()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    foreign_memory::write_f64(vm.native_memory(), address, value)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putDouble(Ljava/lang/Object;JD)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_double_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_double(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putDoubleVolatile(Ljava/lang/Object;JD)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_double_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_double_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putFloat(JF)V", LessThanOrEqual(JAVA_8))]
pub fn put_float_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_float()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    foreign_memory::write_f32(vm.native_memory(), address, value)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putFloat(Ljava/lang/Object;JF)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_float_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_float(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putFloatVolatile(Ljava/lang/Object;JF)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_float_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_float_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putInt(JI)V", LessThanOrEqual(JAVA_8))]
pub fn put_int_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    foreign_memory::write_i32(vm.native_memory(), address, value)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putInt(Ljava/lang/Object;JI)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_int_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_int(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putIntVolatile(Ljava/lang/Object;JI)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_int_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_int_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putLong(JJ)V", LessThanOrEqual(JAVA_8))]
pub fn put_long_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_long()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    foreign_memory::write_i64(vm.native_memory(), address, value)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putLong(Ljava/lang/Object;JJ)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_long_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_long(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putLongVolatile(Ljava/lang/Object;JJ)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_long_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_long_volatile(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putObject(Ljava/lang/Object;JLjava/lang/Object;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_reference(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putObjectVolatile(Ljava/lang/Object;JLjava/lang/Object;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_object_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_reference_volatile(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putOrderedInt(Ljava/lang/Object;JI)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_ordered_int<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_int_release(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putOrderedLong(Ljava/lang/Object;JJ)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_ordered_long<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_long_release(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putOrderedObject(Ljava/lang/Object;JLjava/lang/Object;)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_ordered_object<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_reference_release(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.putShort(JS)V", LessThanOrEqual(JAVA_8))]
pub fn put_short_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_int()?;
    let address = parameters.pop_long()?;
    let vm = thread.vm()?;
    #[expect(clippy::cast_possible_truncation)]
    foreign_memory::write_i16(vm.native_memory(), address, value as i16)?;
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.putShort(Ljava/lang/Object;JS)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_short_2<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_short(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.putShortVolatile(Ljava/lang/Object;JS)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn put_short_volatile<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::put_short_volatile(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.reallocateMemory(JJ)J", LessThanOrEqual(JAVA_8))]
pub fn reallocate_memory<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::reallocate_memory_0(thread, parameters)
}

#[intrinsic_method("sun/misc/Unsafe.registerNatives()V", LessThanOrEqual(JAVA_8))]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/misc/Unsafe.setMemory(Ljava/lang/Object;JJB)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn set_memory<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::set_memory_0(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.shouldBeInitialized(Ljava/lang/Class;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub async fn should_be_initialized<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::should_be_initialized_0(thread, parameters).await
}

#[intrinsic_method(
    "sun/misc/Unsafe.staticFieldBase(Ljava/lang/reflect/Field;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8)
)]
pub fn static_field_base<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::static_field_base_0(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.staticFieldOffset(Ljava/lang/reflect/Field;)J",
    LessThanOrEqual(JAVA_8)
)]
pub async fn static_field_offset<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::static_field_offset_0(thread, parameters).await
}

#[intrinsic_method("sun/misc/Unsafe.storeFence()V", LessThanOrEqual(JAVA_8))]
pub fn store_fence<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::store_fence(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.throwException(Ljava/lang/Throwable;)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn throw_exception<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::throw_exception(thread, parameters)
}

#[intrinsic_method(
    "sun/misc/Unsafe.tryMonitorEnter(Ljava/lang/Object;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn try_monitor_enter<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(reference) = parameters.pop_reference()? else {
        return Err(ristretto_types::JavaError::NullPointerException(None).into());
    };
    let Some(id) = crate::get_monitor_id(&reference) else {
        return Ok(Some(Value::from(false)));
    };
    let vm = thread.vm()?;
    let monitor = vm.monitor_registry().monitor(id);
    let logical_id = thread.logical_thread_id();
    let acquired = reference.try_inflate_monitor_sync()
        && monitor.try_acquire(logical_id)?
        && if reference.try_inflate_monitor_sync() {
            true
        } else {
            let _ = monitor.release(logical_id);
            false
        };
    Ok(Some(Value::from(acquired)))
}

#[intrinsic_method(
    "sun/misc/Unsafe.unpark(Ljava/lang/Object;)V",
    LessThanOrEqual(JAVA_8),
    fast_sync = unpark_fast
)]
pub async fn unpark<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    jdk::internal::misc::r#unsafe::unpark(thread, parameters).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jdk::internal::misc::r#unsafe::{
        BOOLEAN_SIZE, BYTE_SIZE, CHAR_SIZE, DOUBLE_SIZE, FLOAT_SIZE, INT_SIZE, LONG_SIZE,
        REFERENCE_SIZE, SHORT_SIZE, STATIC_FIELD_OFFSET_MASK,
    };
    use ristretto_types::JavaObject;

    /// Creates a java.lang.reflect.Field for testing purposes.
    /// Java 8 Field constructor: (Class, String, Class, int, int, String, byte[])
    async fn create_field<T: Thread + 'static>(thread: &T) -> Result<Value> {
        let string_class = thread.class("java/lang/String").await?;
        let string_class_object = string_class.to_object(thread).await?;
        let descriptor =
            "Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;IILjava/lang/String;[B";
        let parameters = vec![
            string_class_object,              // Declaring Class
            "value".to_object(thread).await?, // Field name
            Value::Object(None),              // Type
            Value::Int(0),                    // Modifiers
            Value::Int(0),                    // Slot
            "[B".to_object(thread).await?,    // Signature
            Value::Object(None),              // Annotations
        ];
        thread
            .object("java/lang/reflect/Field", descriptor, &parameters)
            .await
    }

    #[tokio::test]
    async fn test_address_size() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = address_size(thread, Parameters::default())?;
        let pointer_size = i32::try_from(REFERENCE_SIZE)?;
        assert_eq!(result, Some(Value::Int(pointer_size)));
        Ok(())
    }

    #[tokio::test]
    async fn test_allocate_instance() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let class = thread.class("java.lang.Object").await?;
        let class_object = class.to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(class_object);
        let result = allocate_instance(thread, parameters).await?;
        assert!(matches!(result, Some(Value::Object(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_allocate_memory() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let mut parameters = Parameters::default();
        parameters.push(Value::Long(100)); // bytes to allocate
        let result = allocate_memory(thread, parameters)?;
        let addr = result.expect("address").as_i64()?;
        assert!(
            addr != 0 && addr % 4096 == 0,
            "Expected page-aligned non-zero managed memory address, got {addr}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_allocate_memory_out_of_memory() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(512 * 1024 * 1024 + 1);
        let result = allocate_memory(thread, parameters);
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(
                ristretto_types::JavaError::OutOfMemoryError(_)
            ))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn test_array_base_offset() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = array_base_offset(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_array_index_scale() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let tests = vec![
            ("[Z", BOOLEAN_SIZE),
            ("[B", BYTE_SIZE),
            ("[C", CHAR_SIZE),
            ("[S", SHORT_SIZE),
            ("[I", INT_SIZE),
            ("[F", FLOAT_SIZE),
            ("[J", LONG_SIZE),
            ("[D", DOUBLE_SIZE),
            ("[Ljava/lang/Object;", REFERENCE_SIZE),
        ];

        for (class_name, expected_scale) in tests {
            let expected_scale = i32::try_from(expected_scale)?;
            let class = thread.class(class_name).await?;
            let class_object = class.to_object(&thread).await?;
            let parameters = Parameters::new(vec![class_object]);
            let result = array_index_scale(thread.clone(), parameters)
                .await?
                .expect("scale");
            let scale = result.as_i32()?;
            assert_eq!(expected_scale, scale);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ensure_class_initialized() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let string_class = thread.class("java/lang/String").await?;
        let class_object = string_class.to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(class_object);
        let result = ensure_class_initialized(thread, parameters).await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_free_memory() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        // First allocate memory, then free it
        let mut alloc_params = Parameters::default();
        alloc_params.push(Value::Long(64));
        let result = allocate_memory(thread.clone(), alloc_params)?;
        let addr = result.expect("address").as_i64()?;
        let mut free_params = Parameters::default();
        free_params.push(Value::Long(addr));
        let result = free_memory(thread, free_params)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_full_fence() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = full_fence(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_address() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        let result = get_address(thread, parameters)?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_byte_1() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let address = vm
            .native_memory()
            .allocate(1)
            .expect("native memory allocation");
        vm.native_memory().write_i8(address, -42);
        let mut parameters = Parameters::default();
        parameters.push_long(address);
        let result = get_byte_1(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(-42)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_char_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        let result = get_char_1(thread, parameters)?;
        assert_eq!(result, Some(Value::from(0 as char)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_double_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        let result = get_double_1(thread, parameters)?;
        assert_eq!(result, Some(Value::from(0.0f64)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_float_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        let result = get_float_1(thread, parameters)?;
        assert_eq!(result, Some(Value::from(0.0f32)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_int_1() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let address = vm
            .native_memory()
            .allocate(4)
            .expect("native memory allocation");
        vm.native_memory().write_i32(address, 0x1234_5678);
        let mut parameters = Parameters::default();
        parameters.push_long(address);
        let result = get_int_1(thread, parameters)?;
        assert_eq!(result, Some(Value::Int(0x1234_5678)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_long_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        let result = get_long_1(thread, parameters)?;
        assert_eq!(result, Some(Value::Long(0)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_short_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        let result = get_short_1(thread, parameters)?;
        assert_eq!(result, Some(Value::from(0i16)));
        Ok(())
    }

    #[tokio::test]
    async fn test_load_fence() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = load_fence(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_monitor_enter() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = monitor_enter(thread.clone(), Parameters::default()).await;
        assert!(result.is_err());

        let object = thread.object("java/lang/Object", "", &[]).await?;
        monitor_enter(thread.clone(), Parameters::new(vec![object.clone()])).await?;
        monitor_exit(thread, Parameters::new(vec![object]))?;
        Ok(())
    }

    #[tokio::test]
    async fn test_monitor_exit() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = monitor_exit(thread, Parameters::default());
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_object_field_offset() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let field = create_field(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(field);
        let value = object_field_offset(thread, parameters)
            .await?
            .expect("offset");
        let offset = value.as_i64()?;
        assert_eq!(offset, i64::try_from(ristretto_gc::HEADER_SIZE)?);
        Ok(())
    }

    #[tokio::test]
    async fn test_page_size() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let value = page_size(thread, Parameters::default())?.expect("page_size");
        let page_size = value.as_i32()?;
        assert_eq!(
            i64::from(page_size),
            ristretto_types::NativeMemory::PAGE_ALIGNMENT
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_put_address() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        parameters.push_long(0);
        let result = put_address(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_put_byte_1() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let address = vm
            .native_memory()
            .allocate(1)
            .expect("native memory allocation");
        let mut parameters = Parameters::default();
        parameters.push_long(address);
        parameters.push_int(-42);
        let result = put_byte_1(thread, parameters)?;
        assert_eq!(result, None);
        assert_eq!(vm.native_memory().read_i8(address), Some(-42));
        Ok(())
    }

    #[tokio::test]
    async fn test_put_char_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        parameters.push_int(0);
        let result = put_char_1(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_put_double_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        parameters.push_double(0.0);
        let result = put_double_1(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_put_float_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        parameters.push_float(0.0);
        let result = put_float_1(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_put_int_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        parameters.push_int(0);
        let result = put_int_1(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_put_long_1() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        let address = vm
            .native_memory()
            .allocate(8)
            .expect("native memory allocation");
        let mut parameters = Parameters::default();
        parameters.push_long(address);
        parameters.push_long(0x0102_0304_0506_0708);
        let result = put_long_1(thread, parameters)?;
        assert_eq!(result, None);
        assert_eq!(
            vm.native_memory().read_i64(address),
            Some(0x0102_0304_0506_0708)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_put_ordered_int() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = put_ordered_int(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_put_ordered_long() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = put_ordered_long(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_put_ordered_object() {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let result = put_ordered_object(thread, Parameters::default()).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_put_short_1() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let mut parameters = Parameters::default();
        parameters.push_long(0);
        parameters.push_int(0);
        let result = put_short_1(thread, parameters)?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_should_be_initialized() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        // Create a Class object for testing; the class is already initialized
        let string_class = thread.class("java/lang/String").await?;
        let class_object = string_class.to_object(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(class_object);
        let result = should_be_initialized(thread, parameters).await?;
        // String class is already initialized, so should return false (should NOT be initialized)
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_base() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let field = create_field(&thread).await?;
        let mut parameters = Parameters::default();
        parameters.push(field);
        let value = static_field_base(thread.clone(), parameters)?.expect("object");
        // static_field_base returns the declaring class (clazz field) of the Field
        let string_class = thread.class("java/lang/String").await?;
        let string_class_object = string_class.to_object(&thread).await?;
        assert_eq!(value, string_class_object);
        Ok(())
    }

    #[tokio::test]
    async fn test_static_field_offset() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await.expect("thread");
        let owner = thread.class("java/lang/Integer").await?;
        let field = thread
            .try_invoke(
                "java/lang/Class",
                "getDeclaredField(Ljava/lang/String;)Ljava/lang/reflect/Field;",
                &[
                    owner.to_object(&thread).await?,
                    "MAX_VALUE".to_object(&thread).await?,
                ],
            )
            .await?;
        let expected = i64::try_from(owner.field_storage_slot(&owner.static_field("MAX_VALUE")?)?)?;

        let mut parameters = Parameters::default();
        parameters.push(field);
        let value = static_field_offset(thread, parameters)
            .await?
            .expect("offset");
        let offset = value.as_i64()?;
        assert_eq!(offset, STATIC_FIELD_OFFSET_MASK | expected);
        Ok(())
    }

    #[tokio::test]
    async fn test_store_fence() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = jdk::internal::misc::r#unsafe::store_fence(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_try_monitor_enter() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;

        // Null target throws NullPointerException.
        let null_result =
            try_monitor_enter(thread.clone(), Parameters::new(vec![Value::Object(None)]));
        assert!(matches!(
            null_result,
            Err(ristretto_types::Error::JavaError(
                ristretto_types::JavaError::NullPointerException(_)
            ))
        ));

        let object = thread.object("java/lang/Object", "", &[]).await?;
        let acquired = try_monitor_enter(thread.clone(), Parameters::new(vec![object.clone()]))?;
        assert_eq!(acquired, Some(Value::from(true)));

        // Reentrant tryMonitorEnter by the same thread succeeds.
        let reentrant = try_monitor_enter(thread.clone(), Parameters::new(vec![object.clone()]))?;
        assert_eq!(reentrant, Some(Value::from(true)));

        // Contended tryMonitorEnter by a different thread returns false.
        let other_thread = vm.create_thread(vm.next_thread_id()?)?;
        let contended =
            try_monitor_enter(other_thread.clone(), Parameters::new(vec![object.clone()]))?;
        assert_eq!(contended, Some(Value::from(false)));

        // Release both reentrant entries, then the other thread can acquire it.
        monitor_exit(thread.clone(), Parameters::new(vec![object.clone()]))?;
        monitor_exit(thread, Parameters::new(vec![object.clone()]))?;
        let acquired_other =
            try_monitor_enter(other_thread.clone(), Parameters::new(vec![object.clone()]))?;
        assert_eq!(acquired_other, Some(Value::from(true)));
        monitor_exit(other_thread, Parameters::new(vec![object]))?;
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_all_java8_unsafe_field_wrappers_and_monitors() -> Result<()> {
        use ristretto_classloader::{Object, Reference};

        let (vm, thread) = crate::test::java8_thread().await?;
        let gc = vm.garbage_collector();
        let arr = Value::try_new_object(gc, Reference::from(vec![0i8; 64]))?;

        // Boolean
        put_boolean(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(1)]),
        )
        .await?;
        assert_eq!(
            get_boolean(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)]),
            )
            .await?,
            Some(Value::Int(1))
        );
        put_boolean_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(0), Value::Int(0)]),
        )
        .await?;
        assert_eq!(
            get_boolean_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(0)]),
            )
            .await?,
            Some(Value::Int(0))
        );

        // Byte
        put_byte_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(1), Value::Int(-9)]),
        )
        .await?;
        assert_eq!(
            get_byte_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(1)]),
            )
            .await?,
            Some(Value::Int(-9))
        );
        put_byte_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(1), Value::Int(12)]),
        )
        .await?;
        assert_eq!(
            get_byte_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(1)]),
            )
            .await?,
            Some(Value::Int(12))
        );

        // Char
        put_char_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(2), Value::Int(65)]),
        )
        .await?;
        assert_eq!(
            get_char_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(2)]),
            )
            .await?,
            Some(Value::Int(65))
        );
        put_char_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(2), Value::Int(66)]),
        )
        .await?;
        assert_eq!(
            get_char_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(2)]),
            )
            .await?,
            Some(Value::Int(66))
        );

        // Short
        put_short_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(4), Value::Int(-300)]),
        )
        .await?;
        assert_eq!(
            get_short_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(4)]),
            )
            .await?,
            Some(Value::Int(-300))
        );
        put_short_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(4), Value::Int(300)]),
        )
        .await?;
        assert_eq!(
            get_short_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(4)]),
            )
            .await?,
            Some(Value::Int(300))
        );

        // Int
        put_int_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Int(1234)]),
        )
        .await?;
        assert_eq!(
            get_int_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)]),
            )
            .await?,
            Some(Value::Int(1234))
        );
        put_int_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(8), Value::Int(5678)]),
        )
        .await?;
        assert_eq!(
            get_int_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(8)]),
            )
            .await?,
            Some(Value::Int(5678))
        );

        // Long & putOrderedLong
        put_long_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Long(1111)]),
        )
        .await?;
        assert_eq!(
            get_long_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(16)]),
            )
            .await?,
            Some(Value::Long(1111))
        );
        put_long_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Long(2222)]),
        )
        .await?;
        assert_eq!(
            get_long_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(16)]),
            )
            .await?,
            Some(Value::Long(2222))
        );
        put_ordered_long(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(16), Value::Long(3333)]),
        )
        .await?;
        assert_eq!(
            get_long_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(16)]),
            )
            .await?,
            Some(Value::Long(3333))
        );

        // Float
        put_float_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(24), Value::Float(1.5)]),
        )
        .await?;
        assert_eq!(
            get_float_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(24)]),
            )
            .await?,
            Some(Value::Float(1.5))
        );
        put_float_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(24), Value::Float(2.5)]),
        )
        .await?;
        assert_eq!(
            get_float_volatile(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(24)]),
            )
            .await?,
            Some(Value::Float(2.5))
        );

        // Double
        put_double_2(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(32), Value::Double(3.5)]),
        )
        .await?;
        assert_eq!(
            get_double_2(
                thread.clone(),
                Parameters::new(vec![arr.clone(), Value::Long(32)]),
            )
            .await?,
            Some(Value::Double(3.5))
        );
        put_double_volatile(
            thread.clone(),
            Parameters::new(vec![arr.clone(), Value::Long(32), Value::Double(4.5)]),
        )
        .await?;
        assert_eq!(
            get_double_volatile(thread.clone(), Parameters::new(vec![arr, Value::Long(32)]),)
                .await?,
            Some(Value::Double(4.5))
        );

        // Object / ObjectVolatile
        let obj_cls = thread.class("java/lang/Object").await?;
        let arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let elem = Value::from_object(gc, Object::new(obj_cls)?);
        let obj_arr = Value::try_new_object(
            gc,
            Reference::try_from((arr_cls, vec![Value::Object(None); 2]))?,
        )?;
        put_object(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_object(
                thread.clone(),
                Parameters::new(vec![obj_arr.clone(), Value::Long(0)]),
            )
            .await?
            .is_some()
        );
        put_object_volatile(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Long(0), elem.clone()]),
        )
        .await?;
        assert!(
            get_object_volatile(
                thread.clone(),
                Parameters::new(vec![obj_arr, Value::Long(0)]),
            )
            .await?
            .is_some()
        );

        // load_fence, store_fence, throw_exception, unpark, monitor_enter/exit null & valid
        assert_eq!(load_fence(thread.clone(), Parameters::default())?, None);
        assert_eq!(store_fence(thread.clone(), Parameters::default())?, None);
        assert!(throw_exception(thread.clone(), Parameters::new(vec![elem.clone()])).is_err());
        assert_eq!(
            unpark(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
            None
        );
        assert!(
            monitor_enter(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await
                .is_err()
        );
        assert!(monitor_exit(thread.clone(), Parameters::new(vec![Value::Object(None)])).is_err());
        monitor_enter(thread.clone(), Parameters::new(vec![elem.clone()])).await?;
        monitor_exit(thread, Parameters::new(vec![elem]))?;
        Ok(())
    }
}
