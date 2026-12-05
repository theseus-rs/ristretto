use crate::management::os;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Equal, GreaterThan, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getCommittedVirtualMemorySize0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_committed_virtual_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::committed_virtual_memory_size())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getCpuLoad0()D",
    GreaterThan(JAVA_11)
)]
pub fn get_cpu_load_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Double(os::system_cpu_load(vm.as_ref()))))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getFreePhysicalMemorySize0()J",
    Equal(JAVA_11)
)]
pub fn get_free_physical_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::free_physical_memory_size())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getFreeMemorySize0()J",
    GreaterThan(JAVA_11)
)]
pub fn get_free_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::free_physical_memory_size())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getFreeSwapSpaceSize0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_free_swap_space_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::free_swap_space_size())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getHostConfiguredCpuCount0()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_host_configured_cpu_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(os::host_configured_cpu_count())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getHostOnlineCpuCount0()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_host_online_cpu_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(os::host_online_cpu_count())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getHostTotalCpuTicks0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_host_total_cpu_ticks_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::host_total_cpu_ticks())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getMaxFileDescriptorCount0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_max_file_descriptor_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::max_file_descriptor_count())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getOpenFileDescriptorCount0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_open_file_descriptor_count_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::open_file_descriptor_count())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getProcessCpuLoad0()D",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_process_cpu_load_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Double(os::process_cpu_load(vm.as_ref()))))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getProcessCpuTime0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_process_cpu_time_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::process_cpu_time_ns())))
}

#[cfg(target_family = "unix")]
#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getSingleCpuLoad0(I)D",
    GreaterThanOrEqual(JAVA_11)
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
    "com/sun/management/internal/OperatingSystemImpl.getSystemCpuLoad0()D",
    Equal(JAVA_11)
)]
pub fn get_system_cpu_load_0<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Double(os::system_cpu_load(vm.as_ref()))))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getTotalMemorySize0()J",
    GreaterThan(JAVA_11)
)]
pub fn get_total_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::total_physical_memory_size())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getTotalPhysicalMemorySize0()J",
    Equal(JAVA_11)
)]
pub fn get_total_physical_memory_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::total_physical_memory_size())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.getTotalSwapSpaceSize0()J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_total_swap_space_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(os::total_swap_space_size())))
}

#[intrinsic_method(
    "com/sun/management/internal/OperatingSystemImpl.initialize0()V",
    GreaterThanOrEqual(JAVA_11)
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
    async fn test_memory_and_cpu_queries() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(initialize_0(thread.clone(), Parameters::default())?.is_none());

        let total_mem = get_total_memory_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(total_mem > 0);
        let free_mem = get_free_memory_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(free_mem >= 0 && free_mem <= total_mem);

        let total_swap = get_total_swap_space_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        let free_swap = get_free_swap_space_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(total_swap >= 0 && free_swap >= 0 && free_swap <= total_swap);

        let committed_vm =
            get_committed_virtual_memory_size_0(thread.clone(), Parameters::default())?
                .expect("long")
                .as_i64()?;
        assert!(committed_vm > 0);

        let proc_cpu = get_process_cpu_time_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(proc_cpu >= 0);

        let conf_cpus = get_host_configured_cpu_count_0(thread.clone(), Parameters::default())?
            .expect("int")
            .as_i32()?;
        let online_cpus = get_host_online_cpu_count_0(thread.clone(), Parameters::default())?
            .expect("int")
            .as_i32()?;
        assert!(conf_cpus >= 1 && online_cpus >= 1);

        let max_fds = get_max_file_descriptor_count_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        let open_fds = get_open_file_descriptor_count_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(max_fds > 0);
        assert!(open_fds >= 0);

        let load = get_cpu_load_0(thread.clone(), Parameters::default())?
            .expect("double")
            .as_f64()?;
        assert!(load.to_bits() == (-1.0f64).to_bits() || (0.0..=1.0).contains(&load));
        let proc_load = get_process_cpu_load_0(thread.clone(), Parameters::default())?
            .expect("double")
            .as_f64()?;
        assert!(proc_load.to_bits() == (-1.0f64).to_bits() || (0.0..=1.0).contains(&proc_load));
        let single_load =
            get_single_cpu_load_0(thread.clone(), Parameters::new(vec![Value::Int(0)]))?
                .expect("double")
                .as_f64()?;
        assert!(single_load.to_bits() == (-1.0f64).to_bits() || (0.0..=1.0).contains(&single_load));
        let ticks = get_host_total_cpu_ticks_0(thread, Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(ticks >= -1);
        Ok(())
    }

    #[tokio::test]
    async fn test_java11_legacy_queries() -> Result<()> {
        let (_vm, thread) = crate::test::java11_thread().await?;
        let total = get_total_physical_memory_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(total > 0);
        let free = get_free_physical_memory_size_0(thread.clone(), Parameters::default())?
            .expect("long")
            .as_i64()?;
        assert!(free >= 0 && free <= total);
        let load = get_system_cpu_load_0(thread, Parameters::default())?
            .expect("double")
            .as_f64()?;
        assert!(load.to_bits() == (-1.0f64).to_bits() || (0.0..=1.0).contains(&load));
        Ok(())
    }
}
