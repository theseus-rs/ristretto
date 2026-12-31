use super::REFERENCE_SIZE;
use crate::java::lang::thread::{ThreadState, set_thread_status};
use ristretto_classfile::VersionSpecification::{Between, Equal, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::{BorrowedReturn, BorrowedValue, FlatReferenceMut, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("jdk/internal/misc/Unsafe.addressSize0()I", Equal(JAVA_11))]
pub fn address_size_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let pointer_size = i32::try_from(REFERENCE_SIZE)?;
    Ok(Some(Value::Int(pointer_size)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.fullFence()V", GreaterThanOrEqual(JAVA_11))]
pub fn full_fence<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.getLoadAverage0([DI)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_load_average_0<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nelems = parameters.pop_int()?;
    let Some(reference) = parameters.pop_reference()? else {
        return Ok(Some(Value::Int(-1)));
    };

    #[cfg(not(target_family = "wasm"))]
    let averages = {
        let Ok(load_avg) = sysinfo::System::load_average() else {
            return Ok(Some(Value::Int(-1)));
        };
        [load_avg.one, load_avg.five, load_avg.fifteen]
    };
    #[cfg(target_family = "wasm")]
    let averages: [f64; 3] = [0.0, 0.0, 0.0];

    let mut guard = reference.as_reference_mut()?;
    let FlatReferenceMut::DoubleArray(array) = &mut guard else {
        return Ok(Some(Value::Int(-1)));
    };

    if nelems < 0 {
        return Ok(Some(Value::Int(0)));
    }
    let nelems = usize::try_from(nelems)?;
    let count = std::cmp::min(nelems, std::cmp::min(3, array.len()));
    for (slot, average) in array.iter_mut().zip(averages.iter()).take(count) {
        *slot = *average;
    }

    Ok(Some(Value::Int(i32::try_from(count)?)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.isBigEndian0()Z", Equal(JAVA_11))]
pub fn is_big_endian_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let big_endian = cfg!(target_endian = "big");
    Ok(Some(Value::from(big_endian)))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.loadFence()V", Between(JAVA_11, JAVA_17))]
pub fn load_fence<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    Ok(None)
}

/// Returns the host operating system's memory page size in bytes (e.g. `4096` on x86_64 Linux,
/// `16384` on Apple Silicon, or `65536` on 64 KiB-page `PowerPC64` / PS3 Linux kernels).
#[must_use]
pub(crate) fn os_page_size() -> i32 {
    #[cfg(unix)]
    {
        let gran = crate::java::nio::os_mapping::allocation_granularity();
        i32::try_from(gran).unwrap_or(4096)
    }
    #[cfg(not(unix))]
    {
        i32::try_from(ristretto_types::NativeMemory::PAGE_ALIGNMENT).unwrap_or(4096)
    }
}

#[intrinsic_method("jdk/internal/misc/Unsafe.pageSize()I", Equal(JAVA_11))]
pub fn page_size<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(os_page_size())))
}

struct ParkGuard<'a> {
    carrier: Value,
    metrics: &'a ristretto_types::ThreadMetrics,
    track_time: bool,
    started_at: Option<std::time::Instant>,
}

impl Drop for ParkGuard<'_> {
    fn drop(&mut self) {
        let _ = set_thread_status(&self.carrier, ThreadState::RUNNABLE);
        let elapsed_ns = self.started_at.map_or(0, |s| {
            u64::try_from(s.elapsed().as_nanos()).unwrap_or(u64::MAX)
        });
        self.metrics.record_waited(elapsed_ns, self.track_time);
    }
}

#[intrinsic_method("jdk/internal/misc/Unsafe.park(ZJ)V", GreaterThanOrEqual(JAVA_11))]
pub async fn park<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let raw_time = parameters.pop_long()?;
    let is_absolute = parameters.pop_bool()?;
    if raw_time < 0 {
        return Ok(None);
    }
    let time = u64::try_from(raw_time)?;
    let carrier_object = thread.carrier_object().await;
    let track_time = thread.vm().is_ok_and(|vm| {
        vm.metrics()
            .thread_contention_monitoring_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
    });
    let state = if time == 0 {
        ThreadState::WAITING
    } else {
        ThreadState::TIMED_WAITING
    };
    let _ = set_thread_status(&carrier_object, state);
    let _guard = ParkGuard {
        carrier: carrier_object,
        metrics: thread.metrics(),
        track_time,
        started_at: if track_time {
            ristretto_types::metrics::monotonic_now()
        } else {
            None
        },
    };
    thread.park(is_absolute, time).await?;
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.registerNatives()V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn register_natives<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if vm.java_major_version() >= JAVA_17.java() {
        let class = thread.class("jdk.internal.misc.UnsafeConstants").await?;
        let address_size = i32::try_from(REFERENCE_SIZE)?;
        class.set_static_value("ADDRESS_SIZE0", Value::Int(address_size))?;
        let big_endian = cfg!(target_endian = "big");
        class.set_static_value("BIG_ENDIAN", Value::from(big_endian))?;
        let unaligned = cfg!(any(target_arch = "x86", target_arch = "x86_64"));
        class.set_static_value("UNALIGNED_ACCESS", Value::from(unaligned))?;
        let page_size = os_page_size();
        class.set_static_value("PAGE_SIZE", Value::Int(page_size))?;
    }
    Ok(None)
}

#[intrinsic_method("jdk/internal/misc/Unsafe.storeFence()V", Between(JAVA_11, JAVA_17))]
pub fn store_fence<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.throwException(Ljava/lang/Throwable;)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn throw_exception<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let throwable = parameters.pop()?;
    Err(ristretto_types::Error::Throwable(throwable))
}

#[intrinsic_method("jdk/internal/misc/Unsafe.unalignedAccess0()Z", Equal(JAVA_11))]
pub fn unaligned_access_0<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(false)))
}

/// Zero-refcount fast path for `Unsafe.unpark(Object)` avoiding async dispatch when the target
/// thread's `eetop` field and `thread_handles` map are uncontended.
///
/// # Errors
/// Returns an error if the VM cannot be accessed.
pub fn unpark_fast<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[BorrowedValue<'_>],
) -> Result<Option<BorrowedReturn>> {
    let [_, BorrowedValue::Object(target)] = args else {
        return Ok(None);
    };
    let Some(target) = target else {
        return Ok(Some(BorrowedReturn::Void));
    };
    let Some(thread_id) = target.field_i64_fast("eetop") else {
        return Ok(None);
    };
    if thread_id == 0 {
        return Ok(Some(BorrowedReturn::Void));
    }
    let Ok(tid) = u64::try_from(thread_id) else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let Some(_) = vm
        .thread_handles()
        .try_with_sync(&tid, |handle| handle.thread.unpark())
    else {
        return Ok(None);
    };
    Ok(Some(BorrowedReturn::Void))
}

#[intrinsic_method(
    "jdk/internal/misc/Unsafe.unpark(Ljava/lang/Object;)V",
    GreaterThanOrEqual(JAVA_11),
    fast_sync = unpark_fast
)]
pub async fn unpark<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let target_object = parameters.pop()?;
    // unpark(null) is a no-op per JVM spec
    let thread_id = {
        let Ok(target_object) = target_object.as_object_ref() else {
            return Ok(None);
        };
        let Ok(eetop) = target_object.value("eetop") else {
            return Ok(None);
        };
        eetop.as_i64().unwrap_or(0)
    };
    if thread_id == 0 {
        return Ok(None);
    }
    let thread_id = u64::try_from(thread_id)?;
    let vm = thread.vm()?;
    let thread_handles = vm.thread_handles();
    if let Some(thread_handle) = thread_handles.get(&thread_id).await {
        thread_handle.thread.unpark();
    }
    Ok(None)
}
