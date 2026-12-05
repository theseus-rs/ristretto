use crate::management::os;
use ristretto_classfile::JAVA_8;
#[cfg(target_family = "unix")]
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getCommittedVirtualMemorySize0()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_committed_virtual_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::committed_virtual_memory_size())))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getFreePhysicalMemorySize0()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_free_physical_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::free_physical_memory_size())))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getFreeSwapSpaceSize0()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_free_swap_space_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::free_swap_space_size())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getHostConfiguredCpuCount0()I",
    Equal(JAVA_8)
)]
pub fn get_host_configured_cpu_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(os::host_configured_cpu_count())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getHostOnlineCpuCount0()I",
    Equal(JAVA_8)
)]
pub fn get_host_online_cpu_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(os::host_online_cpu_count())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getHostTotalCpuTicks0()J",
    Equal(JAVA_8)
)]
pub fn get_host_total_cpu_ticks_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::host_total_cpu_ticks())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getMaxFileDescriptorCount0()J",
    Equal(JAVA_8)
)]
pub fn get_max_file_descriptor_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::max_file_descriptor_count())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getOpenFileDescriptorCount0()J",
    Equal(JAVA_8)
)]
pub fn get_open_file_descriptor_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::open_file_descriptor_count())))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getProcessCpuLoad0()D",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_process_cpu_load_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Double(os::process_cpu_load(vm.as_ref()))))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getProcessCpuTime0()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_process_cpu_time_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::process_cpu_time_ns())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getSingleCpuLoad0(I)D",
    Equal(JAVA_8)
)]
pub fn get_single_cpu_load_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let cpu_num = parameters.pop_int()?;
    let vm = thread.vm()?;
    Ok(Some(Value::Double(os::single_cpu_load(
        vm.as_ref(),
        cpu_num,
    ))))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getSystemCpuLoad0()D",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_system_cpu_load_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Double(os::system_cpu_load(vm.as_ref()))))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getTotalPhysicalMemorySize0()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_total_physical_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::total_physical_memory_size())))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.getTotalSwapSpaceSize0()J",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_total_swap_space_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::total_swap_space_size())))
}

#[intrinsic_method(
    "sun/management/OperatingSystemImpl.initialize0()V",
    LessThanOrEqual(JAVA_8)
)]
pub fn initialize_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(all(test, target_family = "unix", not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_java8_operating_system_queries() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        assert!(initialize_0(thread.clone(), Parameters::default())?.is_none());
        let total = get_total_physical_memory_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(total > 0);
        let free = get_free_physical_memory_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(free >= 0 && free <= total);
        let _ = get_committed_virtual_memory_size_0(thread.clone(), Parameters::default())?;
        let _ = get_total_swap_space_size_0(thread.clone(), Parameters::default())?;
        let _ = get_free_swap_space_size_0(thread.clone(), Parameters::default())?;
        let _ = get_process_cpu_time_0(thread.clone(), Parameters::default())?;
        let _ = get_process_cpu_load_0(thread.clone(), Parameters::default())?;
        let _ = get_system_cpu_load_0(thread.clone(), Parameters::default())?;
        let _ = get_host_configured_cpu_count_0(thread.clone(), Parameters::default())?;
        let _ = get_host_online_cpu_count_0(thread.clone(), Parameters::default())?;
        let _ = get_host_total_cpu_ticks_0(thread.clone(), Parameters::default())?;
        let _ = get_max_file_descriptor_count_0(thread.clone(), Parameters::default())?;
        let _ = get_open_file_descriptor_count_0(thread.clone(), Parameters::default())?;
        let _ = get_single_cpu_load_0(thread, Parameters::new(vec![Value::Int(0)]))?;
        Ok(())
    }
}
