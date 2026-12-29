//! Shared host OS and per-thread CPU telemetry for `OperatingSystemImpl` and `ThreadImpl`.

#[cfg(not(target_family = "wasm"))]
use crate::management::state::ManagementState;
use ristretto_types::VM;
#[cfg(not(target_family = "wasm"))]
use std::time::{Duration, Instant};
#[cfg(not(target_family = "wasm"))]
use sysinfo::{MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[cfg(not(target_family = "wasm"))]
fn clamp_u64_to_i64(val: u64) -> i64 {
    i64::try_from(val).unwrap_or(i64::MAX)
}

#[cfg(not(target_family = "wasm"))]
fn new_memory_system(ram: bool, swap: bool) -> Option<System> {
    let mut sys = System::new().ok()?;
    let mut kind = MemoryRefreshKind::nothing();
    if ram {
        kind = kind.with_ram();
    }
    if swap {
        kind = kind.with_swap();
    }
    sys.refresh_memory_specifics(kind);
    Some(sys)
}

/// Total physical RAM in bytes, or `-1` if unavailable.
pub(crate) fn total_physical_memory_size() -> i64 {
    #[cfg(not(target_family = "wasm"))]
    {
        new_memory_system(true, false).map_or(-1, |sys| clamp_u64_to_i64(sys.total_memory()))
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Free/available physical RAM in bytes, or `-1` if unavailable.
pub(crate) fn free_physical_memory_size() -> i64 {
    #[cfg(not(target_family = "wasm"))]
    {
        new_memory_system(true, false).map_or(-1, |sys| {
            let avail = sys.available_memory();
            let bytes = if avail > 0 { avail } else { sys.free_memory() };
            clamp_u64_to_i64(bytes)
        })
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Total swap space in bytes, or `-1` if unavailable.
pub(crate) fn total_swap_space_size() -> i64 {
    #[cfg(not(target_family = "wasm"))]
    {
        new_memory_system(false, true).map_or(-1, |sys| clamp_u64_to_i64(sys.total_swap()))
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Free swap space in bytes, or `-1` if unavailable.
pub(crate) fn free_swap_space_size() -> i64 {
    #[cfg(not(target_family = "wasm"))]
    {
        new_memory_system(false, true).map_or(-1, |sys| clamp_u64_to_i64(sys.free_swap()))
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Committed virtual memory size of the current process in bytes, or `-1` if unavailable.
pub(crate) fn committed_virtual_memory_size() -> i64 {
    #[cfg(not(target_family = "wasm"))]
    {
        let Ok(mut sys) = System::new() else {
            return -1;
        };
        let pid = Pid::from_u32(std::process::id());
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        sys.process(pid)
            .map_or(-1, |p| clamp_u64_to_i64(p.virtual_memory()))
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Total process CPU time (user + system) in nanoseconds, or `-1` if unavailable.
pub(crate) fn process_cpu_time_ns() -> i64 {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX getrusage for process CPU time")]
        {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
            // SAFETY: `usage` is valid writable storage for `getrusage(RUSAGE_SELF)`.
            let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
            if rc == 0 {
                // SAFETY: `getrusage` succeeded and initialized `usage`.
                let u = unsafe { usage.assume_init() };
                let user_ns = i128::from(u.ru_utime.tv_sec)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(i128::from(u.ru_utime.tv_usec).saturating_mul(1_000));
                let sys_ns = i128::from(u.ru_stime.tv_sec)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(i128::from(u.ru_stime.tv_usec).saturating_mul(1_000));
                return i64::try_from(user_ns.saturating_add(sys_ns).max(0)).unwrap_or(i64::MAX);
            }
        }
        -1
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        #[expect(unsafe_code, reason = "Win32 GetProcessTimes for process CPU time")]
        {
            let mut create = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut exit = create;
            let mut kernel = create;
            let mut user = create;
            // SAFETY: Valid `FILETIME` pointers passed to `GetProcessTimes`.
            let ok = unsafe {
                GetProcessTimes(
                    GetCurrentProcess(),
                    &raw mut create,
                    &raw mut exit,
                    &raw mut kernel,
                    &raw mut user,
                )
            };
            if ok != 0 {
                let k = (u64::from(kernel.dwHighDateTime) << 32) | u64::from(kernel.dwLowDateTime);
                let u = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
                // Windows FILETIME ticks are 100-nanosecond intervals.
                return clamp_u64_to_i64(k.saturating_add(u).saturating_mul(100));
            }
        }
        -1
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Recent system-wide CPU load in `[0.0, 1.0]`, or `-1.0` if unavailable / baseline not yet ready.
pub(crate) fn system_cpu_load<V: VM + ?Sized>(vm: &V) -> f64 {
    #[cfg(not(target_family = "wasm"))]
    {
        let Ok(state) = ManagementState::for_vm(vm) else {
            return -1.0;
        };
        let mut sampler = state.os_sampler.lock();
        let now = Instant::now();
        if sampler.system.is_none() {
            let Ok(mut sys) = System::new() else {
                return -1.0;
            };
            sys.refresh_cpu_usage();
            sampler.system = Some(sys);
            sampler.cpu_initialized = true;
            sampler.last_cpu_refresh = Some(now);
            // First sample has no prior tick delta; return a valid 0.0 or -1.0 (HotSpot returns
            // either a valid load or -1.0 before the first interval elapses).
            return -1.0;
        }
        let should_refresh = sampler
            .last_cpu_refresh
            .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(100));
        let crate::management::state::OsCpuSampler {
            system,
            last_cpu_refresh,
            ..
        } = &mut *sampler;
        if let Some(sys) = system.as_mut() {
            if should_refresh {
                sys.refresh_cpu_usage();
                *last_cpu_refresh = Some(now);
            }
            return (f64::from(sys.global_cpu_usage()) / 100.0).clamp(0.0, 1.0);
        }
        -1.0
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = vm;
        -1.0
    }
}

/// Recent single-CPU load in `[0.0, 1.0]`, or `-1.0` if out of range or unavailable.
pub(crate) fn single_cpu_load<V: VM + ?Sized>(vm: &V, cpu_num: i32) -> f64 {
    #[cfg(not(target_family = "wasm"))]
    {
        let Ok(cpu_idx) = usize::try_from(cpu_num) else {
            return -1.0;
        };
        let Ok(state) = ManagementState::for_vm(vm) else {
            return -1.0;
        };
        let mut sampler = state.os_sampler.lock();
        let now = Instant::now();
        if sampler.system.is_none() {
            let Ok(mut sys) = System::new() else {
                return -1.0;
            };
            sys.refresh_cpu_usage();
            sampler.system = Some(sys);
            sampler.cpu_initialized = true;
            sampler.last_cpu_refresh = Some(now);
            return -1.0;
        }
        let should_refresh = sampler
            .last_cpu_refresh
            .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(100));
        let crate::management::state::OsCpuSampler {
            system,
            last_cpu_refresh,
            ..
        } = &mut *sampler;
        if let Some(sys) = system.as_mut() {
            if should_refresh {
                sys.refresh_cpu_usage();
                *last_cpu_refresh = Some(now);
            }
            return sys
                .cpus()
                .get(cpu_idx)
                .map_or(-1.0, |cpu| (f64::from(cpu.usage()) / 100.0).clamp(0.0, 1.0));
        }
        -1.0
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (vm, cpu_num);
        -1.0
    }
}

/// Recent JVM process CPU load in `[0.0, 1.0]`, or `-1.0` if unavailable / first sample.
pub(crate) fn process_cpu_load<V: VM + ?Sized>(vm: &V) -> f64 {
    #[cfg(not(target_family = "wasm"))]
    {
        let cpu_ns = process_cpu_time_ns();
        if cpu_ns < 0 {
            return -1.0;
        }
        let Ok(state) = ManagementState::for_vm(vm) else {
            return -1.0;
        };
        let mut sampler = state.os_sampler.lock();
        let now = Instant::now();
        if let (Some(prev_cpu), Some(prev_wall)) =
            (sampler.last_proc_cpu_ns, sampler.last_proc_wall)
        {
            let wall_ns = now.duration_since(prev_wall).as_nanos();
            if wall_ns < 1_000_000 {
                // Less than 1ms elapsed: return previous sampled load if valid.
                return sampler.last_proc_load;
            }
            let cpu_delta = cpu_ns.saturating_sub(prev_cpu).max(0);
            let cpus = f64::from(host_online_cpu_count().max(1));
            #[expect(
                clippy::cast_precision_loss,
                reason = "CPU load ratio is inherently approximate f64 in [0.0, 1.0]"
            )]
            let load = ((cpu_delta as f64) / ((wall_ns as f64) * cpus)).clamp(0.0, 1.0);
            sampler.last_proc_cpu_ns = Some(cpu_ns);
            sampler.last_proc_wall = Some(now);
            sampler.last_proc_load = load;
            load
        } else {
            sampler.last_proc_cpu_ns = Some(cpu_ns);
            sampler.last_proc_wall = Some(now);
            -1.0
        }
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = vm;
        -1.0
    }
}

/// Maximum open file descriptor limit for this process (`RLIMIT_NOFILE`), or `-1` on Windows/wasm.
pub(crate) fn max_file_descriptor_count() -> i64 {
    #[cfg(unix)]
    {
        if let Ok(limit) = System::open_files_limit() {
            return i64::try_from(limit).unwrap_or(i64::MAX);
        }
        #[expect(unsafe_code, reason = "POSIX getrlimit(RLIMIT_NOFILE)")]
        {
            let mut rl = std::mem::MaybeUninit::<libc::rlimit>::zeroed();
            // SAFETY: `rl` is valid writable storage.
            if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, rl.as_mut_ptr()) } == 0 {
                // SAFETY: `getrlimit` succeeded and initialized `rl`.
                let rl = unsafe { rl.assume_init() };
                return i64::try_from(rl.rlim_cur).unwrap_or(i64::MAX);
            }
        }
        -1
    }
    #[cfg(not(unix))]
    {
        -1
    }
}

/// Current number of open file descriptors in this process, or `-1` on Windows/wasm.
pub(crate) fn open_file_descriptor_count() -> i64 {
    #[cfg(unix)]
    {
        if let Ok(mut sys) = System::new() {
            let pid = Pid::from_u32(std::process::id());
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing(),
            );
            if let Some(count) = sys.process(pid).and_then(sysinfo::Process::open_files) {
                return i64::try_from(count).unwrap_or(i64::MAX);
            }
        }
        #[cfg(target_os = "linux")]
        if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
            return i64::try_from(entries.count()).unwrap_or(i64::MAX);
        }
        #[cfg(target_os = "macos")]
        if let Ok(entries) = std::fs::read_dir("/dev/fd") {
            return i64::try_from(entries.count()).unwrap_or(i64::MAX);
        }
        -1
    }
    #[cfg(not(unix))]
    {
        -1
    }
}

/// Number of configured host CPUs (`_SC_NPROCESSORS_CONF` on Unix).
pub(crate) fn host_configured_cpu_count() -> i32 {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX sysconf(_SC_NPROCESSORS_CONF)")]
        // SAFETY: `sysconf` with `_SC_NPROCESSORS_CONF` is always safe to call.
        let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
        if n > 0 {
            return i32::try_from(n).unwrap_or(i32::MAX);
        }
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::thread::available_parallelism().map_or(1, |n| i32::try_from(n.get()).unwrap_or(1))
    }
    #[cfg(target_family = "wasm")]
    {
        1
    }
}

/// Number of online host CPUs (`_SC_NPROCESSORS_ONLN` on Unix).
pub(crate) fn host_online_cpu_count() -> i32 {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "POSIX sysconf(_SC_NPROCESSORS_ONLN)")]
        // SAFETY: `sysconf` with `_SC_NPROCESSORS_ONLN` is always safe to call.
        let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
        if n > 0 {
            return i32::try_from(n).unwrap_or(i32::MAX);
        }
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::thread::available_parallelism().map_or(1, |n| i32::try_from(n.get()).unwrap_or(1))
    }
    #[cfg(target_family = "wasm")]
    {
        1
    }
}

/// Total host CPU ticks from `/proc/stat` on Linux, or `-1` on other platforms.
pub(crate) fn host_total_cpu_ticks() -> i64 {
    #[cfg(target_os = "linux")]
    {
        let Ok(content) = std::fs::read_to_string("/proc/stat") else {
            return -1;
        };
        let Some(first_line) = content.lines().next() else {
            return -1;
        };
        if !first_line.starts_with("cpu ") {
            return -1;
        }
        let sum: u64 = first_line
            .split_whitespace()
            .skip(1)
            .filter_map(|tok| tok.parse::<u64>().ok())
            .sum();
        clamp_u64_to_i64(sum)
    }
    #[cfg(not(target_os = "linux"))]
    {
        -1
    }
}

/// Current OS thread total CPU time (user + system) in nanoseconds, or `-1` if unavailable.
pub(crate) fn current_thread_total_cpu_time_ns() -> i64 {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        #[expect(unsafe_code, reason = "POSIX clock_gettime(CLOCK_THREAD_CPUTIME_ID)")]
        {
            let mut ts = std::mem::MaybeUninit::<libc::timespec>::zeroed();
            // SAFETY: `ts` is valid writable storage for `clock_gettime`.
            if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, ts.as_mut_ptr()) } == 0 {
                // SAFETY: `clock_gettime` succeeded and initialized `ts`.
                let ts = unsafe { ts.assume_init() };
                let total = i128::from(ts.tv_sec)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(i128::from(ts.tv_nsec));
                return i64::try_from(total.max(0)).unwrap_or(i64::MAX);
            }
        }
        -1
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        process_cpu_time_ns()
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

        #[expect(
            unsafe_code,
            reason = "Win32 GetThreadTimes for current thread CPU time"
        )]
        {
            let mut create = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut exit = create;
            let mut kernel = create;
            let mut user = create;
            // SAFETY: Valid `FILETIME` pointers passed to `GetThreadTimes`.
            let ok = unsafe {
                GetThreadTimes(
                    GetCurrentThread(),
                    &raw mut create,
                    &raw mut exit,
                    &raw mut kernel,
                    &raw mut user,
                )
            };
            if ok != 0 {
                let k = (u64::from(kernel.dwHighDateTime) << 32) | u64::from(kernel.dwLowDateTime);
                let u = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
                return clamp_u64_to_i64(k.saturating_add(u).saturating_mul(100));
            }
        }
        -1
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

/// Current OS thread user-mode CPU time in nanoseconds, or `-1` if unavailable.
pub(crate) fn current_thread_user_cpu_time_ns() -> i64 {
    #[cfg(target_os = "linux")]
    {
        #[expect(
            unsafe_code,
            reason = "Linux getrusage(RUSAGE_THREAD) for user CPU time"
        )]
        {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
            // SAFETY: `usage` is valid writable storage for `getrusage(RUSAGE_THREAD)`.
            if unsafe { libc::getrusage(libc::RUSAGE_THREAD, usage.as_mut_ptr()) } == 0 {
                // SAFETY: `getrusage` succeeded and initialized `usage`.
                let u = unsafe { usage.assume_init() };
                let user_ns = i128::from(u.ru_utime.tv_sec)
                    .saturating_mul(1_000_000_000)
                    .saturating_add(i128::from(u.ru_utime.tv_usec).saturating_mul(1_000));
                return i64::try_from(user_ns.max(0)).unwrap_or(i64::MAX);
            }
        }
        current_thread_total_cpu_time_ns()
    }
    #[cfg(target_os = "macos")]
    {
        // macOS does not expose `RUSAGE_THREAD`; use thread CPU clock (consistent & <= total).
        current_thread_total_cpu_time_ns()
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        current_thread_total_cpu_time_ns()
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};

        #[expect(
            unsafe_code,
            reason = "Win32 GetThreadTimes for current thread user CPU time"
        )]
        {
            let mut create = FILETIME {
                dwLowDateTime: 0,
                dwHighDateTime: 0,
            };
            let mut exit = create;
            let mut kernel = create;
            let mut user = create;
            // SAFETY: Valid `FILETIME` pointers passed to `GetThreadTimes`.
            let ok = unsafe {
                GetThreadTimes(
                    GetCurrentThread(),
                    &raw mut create,
                    &raw mut exit,
                    &raw mut kernel,
                    &raw mut user,
                )
            };
            if ok != 0 {
                let u = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
                return clamp_u64_to_i64(u.saturating_mul(100));
            }
        }
        -1
    }
    #[cfg(target_family = "wasm")]
    {
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use ristretto_types::Result;

    #[test]
    fn test_memory_and_fd_and_cpu_queries() {
        #[cfg(not(target_family = "wasm"))]
        {
            assert_eq!(clamp_u64_to_i64(42), 42);
            assert_eq!(clamp_u64_to_i64(u64::MAX), i64::MAX);
        }
        assert!(total_physical_memory_size() >= -1);
        assert!(free_physical_memory_size() >= -1);
        assert!(total_swap_space_size() >= -1);
        assert!(free_swap_space_size() >= -1);
        assert!(committed_virtual_memory_size() >= -1);
        assert!(process_cpu_time_ns() >= -1);
        assert!(max_file_descriptor_count() >= -1);
        assert!(open_file_descriptor_count() >= -1);
        assert!(host_configured_cpu_count() >= 1);
        assert!(host_online_cpu_count() >= 1);
        assert!(host_total_cpu_ticks() >= -1);
        assert!(current_thread_total_cpu_time_ns() >= -1);
        assert!(current_thread_user_cpu_time_ns() >= -1);
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_system_and_single_cpu_load_samplers() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let state = ManagementState::for_vm(vm.as_ref())?;

        // System CPU load: initial sample returns -1.0, cached sample returns [0, 1],
        // refreshed sample after backdated timestamp returns [0, 1].
        let first = system_cpu_load(vm.as_ref());
        assert_eq!(first.to_bits(), (-1.0f64).to_bits());
        let cached = system_cpu_load(vm.as_ref());
        assert!((0.0..=1.0).contains(&cached));
        state.os_sampler.lock().last_cpu_refresh =
            Instant::now().checked_sub(Duration::from_millis(200));
        let refreshed = system_cpu_load(vm.as_ref());
        assert!((0.0..=1.0).contains(&refreshed));

        // Single CPU load: negative index, uninitialized sampler, valid CPU 0 (cached & refreshed), out-of-range CPU.
        assert_eq!(
            single_cpu_load(vm.as_ref(), -1).to_bits(),
            (-1.0f64).to_bits()
        );
        state.os_sampler.lock().system = None;
        assert_eq!(
            single_cpu_load(vm.as_ref(), 0).to_bits(),
            (-1.0f64).to_bits()
        );
        let cpu0 = single_cpu_load(vm.as_ref(), 0);
        assert!((0.0..=1.0).contains(&cpu0));
        state.os_sampler.lock().last_cpu_refresh =
            Instant::now().checked_sub(Duration::from_millis(200));
        let cpu0_refreshed = single_cpu_load(vm.as_ref(), 0);
        assert!((0.0..=1.0).contains(&cpu0_refreshed));
        assert_eq!(
            single_cpu_load(vm.as_ref(), 999_999).to_bits(),
            (-1.0f64).to_bits()
        );
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    #[tokio::test]
    async fn test_process_cpu_load_sampler() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let state = ManagementState::for_vm(vm.as_ref())?;

        let p_first = process_cpu_load(vm.as_ref());
        assert_eq!(p_first.to_bits(), (-1.0f64).to_bits());
        let p_imm = process_cpu_load(vm.as_ref());
        assert!((-1.0..=1.0).contains(&p_imm));
        state.os_sampler.lock().last_proc_wall =
            Instant::now().checked_sub(Duration::from_millis(50));
        let p_elapsed = process_cpu_load(vm.as_ref());
        assert!((0.0..=1.0).contains(&p_elapsed));
        Ok(())
    }
}
