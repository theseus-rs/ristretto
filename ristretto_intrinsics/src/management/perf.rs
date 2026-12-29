//! Shared implementation for `jdk.internal.perf.Perf` (JDK 11+) and `sun.misc.Perf` (JDK 8),
//! including an `hsperfdata` v2.0 binary snapshot serializer.

use crate::java::lang::thread::live_thread_counts;
use crate::management::state::{GC_MANAGER_NAME, ManagementState, PerfCounterEntry};
use ristretto_classloader::{Reference, Value};
use ristretto_types::JavaError::{IllegalArgumentException, IoException, NullPointerException};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Monotonic high-resolution counter ticks (nanoseconds, matching `highResFrequency() == 1e9`).
pub(crate) fn high_res_counter() -> Value {
    let ticks = ristretto_gc::clock::monotonic_time_ns().unwrap_or(0);
    Value::Long(ticks.cast_signed())
}

/// High-resolution counter frequency in Hz (1 GHz = nanosecond resolution).
pub(crate) fn high_res_frequency() -> Value {
    Value::Long(1_000_000_000)
}

async fn wrap_byte_array<T: Thread + 'static>(
    thread: &Arc<T>,
    bytes: Vec<u8>,
) -> Result<(Value, Value)> {
    let vm = thread.vm()?;
    let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
    let arr_val =
        Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed)).await?;
    let buffer = thread
        .try_invoke(
            "java.nio.ByteBuffer",
            "wrap([B)Ljava/nio/ByteBuffer;",
            std::slice::from_ref(&arr_val),
        )
        .await?;
    Ok((arr_val, buffer))
}

/// Shared implementation of `Perf.createLong(String name, int variability, int units, long value)`.
pub(crate) async fn create_long<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop_long()?;
    let units = parameters.pop_int()?;
    let variability = parameters.pop_int()?;
    let name_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let Some(name_obj) = name_ref else {
        return Err(NullPointerException(Some("name is null".to_string())).into());
    };
    if !(1..=3).contains(&variability) {
        return Err(IllegalArgumentException(format!("Invalid variability: {variability}")).into());
    }
    if !(1..=7).contains(&units) {
        return Err(IllegalArgumentException(format!("Invalid units: {units}")).into());
    }
    let name = name_obj.as_object_view()?.as_string()?;

    // Java PerfCounter accesses the buffer via `bb.order(ByteOrder.nativeOrder()).asLongBuffer()`.
    let bytes = value.to_ne_bytes().to_vec();
    let (backing_array, buffer) = wrap_byte_array(thread, bytes).await?;

    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let mut counters = state.perf_counters.write();
    counters.retain(|c| c.name != name);
    counters.push(PerfCounterEntry {
        name,
        variability: u8::try_from(variability).unwrap_or(1),
        units: u8::try_from(units).unwrap_or(1),
        is_long: true,
        max_length: 0,
        backing_array,
    });
    Ok(Some(buffer))
}

/// Shared implementation of `Perf.createByteArray(String, int, int, byte[], int)`.
pub(crate) async fn create_byte_array<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max_length = parameters.pop_int()?;
    let value_ref = parameters.pop_reference()?;
    let units = parameters.pop_int()?;
    let variability = parameters.pop_int()?;
    let name_ref = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // instance receiver `this`

    let Some(name_obj) = name_ref else {
        return Err(NullPointerException(Some("name is null".to_string())).into());
    };
    let Some(value_obj) = value_ref else {
        return Err(NullPointerException(Some("value is null".to_string())).into());
    };
    if max_length < 0 {
        return Err(IllegalArgumentException(format!("Negative maxLength: {max_length}")).into());
    }
    if !(1..=3).contains(&variability) {
        return Err(IllegalArgumentException(format!("Invalid variability: {variability}")).into());
    }
    if !(1..=7).contains(&units) {
        return Err(IllegalArgumentException(format!("Invalid units: {units}")).into());
    }
    let name = name_obj.as_object_view()?.as_string()?;
    let src_bytes = value_obj.as_bytes()?.to_vec();
    let cap = usize::try_from(max_length)
        .unwrap_or(0)
        .max(src_bytes.len());
    let mut buf = vec![0u8; cap];
    for (dst, &src) in buf.iter_mut().zip(&src_bytes) {
        *dst = src;
    }

    let (backing_array, buffer) = wrap_byte_array(thread, buf).await?;

    let vm = thread.vm()?;
    let state = ManagementState::for_vm(vm.as_ref())?;
    let mut counters = state.perf_counters.write();
    counters.retain(|c| c.name != name);
    counters.push(PerfCounterEntry {
        name,
        variability: u8::try_from(variability).unwrap_or(1),
        units: u8::try_from(units).unwrap_or(5),
        is_long: false,
        max_length: cap,
        backing_array,
    });
    Ok(Some(buffer))
}

enum HsEntryData {
    Long(i64),
    Bytes(Vec<u8>),
}

struct HsEntry {
    name: String,
    units: u8,
    variability: u8,
    data: HsEntryData,
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

/// Serializes `entries` into a `HotSpot` `hsperfdata` v2.0 binary buffer.
fn serialize_hsperfdata(mod_timestamp: i64, entries: &[HsEntry]) -> Vec<u8> {
    const PROLOGUE_SIZE: usize = 32;
    let mut body = Vec::with_capacity(entries.len() * 64);

    for entry in entries {
        let name_bytes = entry.name.as_bytes();
        let name_offset: u32 = 20;
        let name_end = 20 + name_bytes.len() + 1; // NUL-terminated name
        let (data_type, vector_len, data_offset, payload_bytes): (u8, u32, usize, Vec<u8>) =
            match &entry.data {
                HsEntryData::Long(val) => {
                    let off = align_up(name_end, 8);
                    (b'J', 0, off, val.to_ne_bytes().to_vec())
                }
                HsEntryData::Bytes(bytes) => {
                    let off = align_up(name_end, 4);
                    let vlen = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
                    (b'B', vlen, off, bytes.clone())
                }
            };
        let entry_len = align_up(data_offset + payload_bytes.len(), 4);
        let start = body.len();

        let entry_len_u32 = u32::try_from(entry_len).unwrap_or(u32::MAX);
        let data_offset_u32 = u32::try_from(data_offset).unwrap_or(u32::MAX);
        body.extend_from_slice(&entry_len_u32.to_ne_bytes());
        body.extend_from_slice(&name_offset.to_ne_bytes());
        body.extend_from_slice(&vector_len.to_ne_bytes());
        body.push(data_type);
        body.push(1); // flags: supported
        body.push(entry.units);
        body.push(entry.variability);
        body.extend_from_slice(&data_offset_u32.to_ne_bytes());
        body.extend_from_slice(name_bytes);
        body.push(0); // NUL terminator
        body.resize(start + data_offset, 0);
        body.extend_from_slice(&payload_bytes);
        body.resize(start + entry_len, 0);
    }

    let total_size = PROLOGUE_SIZE + body.len();
    let mut out = Vec::with_capacity(total_size);
    // Prologue [0..4]: magic 0xcafec0c0 ALWAYS big-endian!
    out.extend_from_slice(&0xcafe_c0c0u32.to_be_bytes());
    // [4]: byte_order (0 = BE, 1 = LE)
    out.push(u8::from(cfg!(target_endian = "little")));
    // [5]: major_version = 2, [6]: minor_version = 0, [7]: accessible = 1
    out.push(2);
    out.push(0);
    out.push(1);
    // [8..12]: used (native endian)
    out.extend_from_slice(&u32::try_from(total_size).unwrap_or(u32::MAX).to_ne_bytes());
    // [12..16]: overflow = 0
    out.extend_from_slice(&0u32.to_ne_bytes());
    // [16..24]: mod_timestamp (native endian)
    out.extend_from_slice(&mod_timestamp.to_ne_bytes());
    // [24..28]: entry_offset = 32
    out.extend_from_slice(&u32::try_from(PROLOGUE_SIZE).unwrap_or(32).to_ne_bytes());
    // [28..32]: num_entries
    out.extend_from_slice(
        &u32::try_from(entries.len())
            .unwrap_or(u32::MAX)
            .to_ne_bytes(),
    );
    out.extend_from_slice(&body);
    out
}

fn push_long(entries: &mut Vec<HsEntry>, name: &str, units: u8, variability: u8, value: i64) {
    entries.push(HsEntry {
        name: name.to_string(),
        units,
        variability,
        data: HsEntryData::Long(value),
    });
}

fn push_string(entries: &mut Vec<HsEntry>, name: &str, value: &str) {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    entries.push(HsEntry {
        name: name.to_string(),
        units: 5,       // String
        variability: 1, // Constant
        data: HsEntryData::Bytes(bytes),
    });
}

#[expect(
    clippy::too_many_lines,
    reason = "populates standard hsperfdata counters"
)]
async fn build_perf_snapshot<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
    let vm = thread.vm()?;
    let metrics = vm.metrics();
    let gc_stats = vm.garbage_collector().statistics()?;
    let (live, daemon) = live_thread_counts(&*vm).await;
    let live_threads = i64::try_from(live.max(1)).unwrap_or(i64::MAX);
    let daemon_threads = i64::try_from(daemon).unwrap_or(0);

    let now_ticks = ristretto_gc::clock::monotonic_time_ns()
        .unwrap_or(0)
        .cast_signed();
    let uptime_ns = metrics.uptime_ns();
    let app_time_ns = uptime_ns.saturating_sub(gc_stats.total_safepoint_time_ns);

    // Units: 1=None, 2=Bytes, 3=Ticks, 4=Events, 5=String, 6=Hertz
    // Variability: 1=Constant, 2=Monotonic, 3=Variable
    let mut entries = Vec::with_capacity(48);
    push_long(&mut entries, "sun.os.hrt.frequency", 6, 1, 1_000_000_000);
    push_long(&mut entries, "sun.os.hrt.ticks", 3, 2, now_ticks);

    push_long(
        &mut entries,
        "java.cls.loadedClasses",
        4,
        2,
        i64::try_from(metrics.total_loaded_classes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "java.cls.unloadedClasses",
        4,
        2,
        i64::try_from(metrics.unloaded_classes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.initializedClasses",
        4,
        2,
        i64::try_from(metrics.initialized_classes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.loadedBytes",
        2,
        2,
        i64::try_from(metrics.loaded_class_bytes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.unloadedBytes",
        2,
        2,
        i64::try_from(metrics.unloaded_class_bytes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.methodBytes",
        2,
        2,
        i64::try_from(metrics.method_data_bytes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.time",
        3,
        2,
        i64::try_from(metrics.class_load_time_ns.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.classInitTime",
        3,
        2,
        i64::try_from(metrics.class_init_time_ns.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.cls.classVerifyTime",
        3,
        2,
        i64::try_from(metrics.class_verify_time_ns.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );

    push_long(&mut entries, "java.threads.live", 1, 3, live_threads);
    push_long(
        &mut entries,
        "java.threads.livePeak",
        1,
        3,
        i64::try_from(metrics.peak_thread_count.load(Ordering::Relaxed))
            .unwrap_or(i64::MAX)
            .max(live_threads),
    );
    push_long(&mut entries, "java.threads.daemon", 1, 3, daemon_threads);
    push_long(
        &mut entries,
        "java.threads.started",
        4,
        2,
        i64::try_from(metrics.total_started_threads.load(Ordering::Relaxed))
            .unwrap_or(i64::MAX)
            .max(live_threads),
    );

    push_long(
        &mut entries,
        "sun.rt.safepoints",
        4,
        2,
        i64::try_from(gc_stats.safepoint_count).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.rt.safepointTime",
        3,
        2,
        i64::try_from(gc_stats.total_safepoint_time_ns).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.rt.safepointSyncTime",
        3,
        2,
        i64::try_from(gc_stats.safepoint_sync_time_ns).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.rt.applicationTime",
        3,
        2,
        i64::try_from(app_time_ns).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.rt.createVmBeginTime",
        1,
        1,
        metrics.startup_ms(),
    );
    push_long(
        &mut entries,
        "sun.rt.vmInitDoneTime",
        1,
        1,
        metrics.startup_ms(),
    );
    // Bit 0 ('1') = IS_ATTACHABLE, bit 1 ('0') = IS_KERNEL_VM (checked by MonitoredVmUtil.isAttachable).
    push_string(
        &mut entries,
        "sun.rt.jvmCapabilities",
        "1000000000000000000000000000000000000000000000000000000000000000",
    );

    push_long(
        &mut entries,
        "java.ci.totalTime",
        3,
        2,
        i64::try_from(metrics.total_compile_time_ns.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.ci.threads",
        1,
        1,
        i64::from(vm.is_jit_enabled()),
    );
    push_long(
        &mut entries,
        "sun.ci.totalCompiles",
        4,
        2,
        i64::try_from(metrics.total_compiles.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.ci.totalBailouts",
        4,
        2,
        i64::try_from(metrics.total_bailouts.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(&mut entries, "sun.ci.totalInvalidates", 4, 2, 0);
    push_long(
        &mut entries,
        "sun.ci.nmethodCodeSize",
        2,
        3,
        i64::try_from(metrics.compiled_code_bytes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.ci.nmethodSize",
        2,
        3,
        i64::try_from(metrics.compiled_code_bytes.load(Ordering::Relaxed)).unwrap_or(i64::MAX),
    );
    push_string(&mut entries, "sun.ci.lastMethod", "");
    push_long(&mut entries, "sun.ci.lastSize", 2, 3, 0);
    push_long(&mut entries, "sun.ci.lastType", 1, 3, 0);
    push_string(&mut entries, "sun.ci.lastFailedMethod", "");
    push_long(&mut entries, "sun.ci.lastFailedType", 1, 3, 0);
    push_string(&mut entries, "sun.ci.lastInvalidatedMethod", "");
    push_long(&mut entries, "sun.ci.lastInvalidatedType", 1, 3, 0);

    push_long(
        &mut entries,
        "sun.gc.collector.0.invocations",
        4,
        2,
        i64::try_from(gc_stats.collections_completed).unwrap_or(i64::MAX),
    );
    push_long(
        &mut entries,
        "sun.gc.collector.0.time",
        3,
        2,
        i64::try_from(gc_stats.total_collection_time.as_nanos()).unwrap_or(i64::MAX),
    );
    push_string(&mut entries, "sun.gc.collector.0.name", GC_MANAGER_NAME);

    let vm_name = format!(
        "ristretto {} (Java {})",
        env!("CARGO_PKG_VERSION"),
        vm.java_version()
    );
    push_string(&mut entries, "java.property.java.vm.name", &vm_name);
    let vm_info = if vm.is_jit_enabled() {
        "mixed mode"
    } else {
        "interpreted mode"
    };
    push_string(&mut entries, "java.property.java.vm.info", vm_info);
    push_string(
        &mut entries,
        "java.property.java.vm.version",
        env!("CARGO_PKG_VERSION"),
    );
    push_string(
        &mut entries,
        "java.property.java.home",
        &vm.java_home().to_string_lossy(),
    );

    // Append any custom counters registered via createLong / createByteArray.
    let state = ManagementState::for_vm(vm.as_ref())?;
    let custom: Vec<PerfCounterEntry> = state.perf_counters.read().clone();
    for c in custom {
        if let Value::Object(Some(arr)) = &c.backing_array
            && let Ok(bytes) = arr.as_bytes()
        {
            if c.is_long
                && let Some(head) = bytes.get(..8)
            {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(head);
                push_long(
                    &mut entries,
                    &c.name,
                    c.units,
                    c.variability,
                    i64::from_ne_bytes(raw),
                );
            } else {
                let mut b = bytes.to_vec();
                if b.len() < c.max_length {
                    b.resize(c.max_length, 0);
                }
                entries.push(HsEntry {
                    name: c.name,
                    units: c.units,
                    variability: c.variability,
                    data: HsEntryData::Bytes(b),
                });
            }
        }
    }

    let snapshot = serialize_hsperfdata(now_ticks, &entries);
    let (_, buffer) = wrap_byte_array(thread, snapshot).await?;
    Ok(buffer)
}

fn validate_lvmid(lvmid: i32) -> Result<()> {
    #[cfg(not(target_family = "wasm"))]
    let self_pid = i32::try_from(std::process::id()).unwrap_or(0);
    #[cfg(target_family = "wasm")]
    let self_pid = 1;
    if lvmid == 0 || lvmid == self_pid {
        Ok(())
    } else {
        Err(IoException(format!("{lvmid} not found")).into())
    }
}

/// Shared implementation of `Perf.attach(String user, int lvmid, int mode)` (JDK 8–17).
pub(crate) async fn attach<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let lvmid = parameters.pop_int()?;
    let _user = parameters.pop_reference()?;
    let _ = parameters.pop_reference(); // receiver `this`
    if mode != 0 && mode != 1 {
        return Err(IllegalArgumentException(format!("Invalid attach mode: {mode}")).into());
    }
    validate_lvmid(lvmid)?;
    Ok(Some(build_perf_snapshot(thread).await?))
}

/// Shared implementation of `Perf.attach0(int lvmid)` (JDK 21+).
pub(crate) async fn attach_0<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lvmid = parameters.pop_int()?;
    let _ = parameters.pop_reference(); // receiver `this`
    validate_lvmid(lvmid)?;
    Ok(Some(build_perf_snapshot(thread).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::VerifyMode;
    use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION};
    use ristretto_gc::GarbageCollector;
    use ristretto_types::JavaObject;
    use ristretto_vm::{ConfigurationBuilder, Thread as VmThread, VM as RistrettoVm};
    use std::path::PathBuf;

    #[tokio::test]
    async fn test_create_long_validation_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let name = "test.counter".to_object(thread.as_ref()).await?;

        for (n, var, units) in [
            (Value::Object(None), 1, 1),
            (name.clone(), 0, 1),
            (name, 1, 8),
        ] {
            let res = create_long(
                &thread,
                Parameters::new(vec![
                    Value::Object(None),
                    n,
                    Value::Int(var),
                    Value::Int(units),
                    Value::Long(0),
                ]),
            )
            .await;
            assert!(res.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_create_byte_array_validation_errors() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let name = "test.bytes".to_object(thread.as_ref()).await?;
        let data = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![b'a'.cast_signed(), b'b'.cast_signed()]),
        )
        .await?;

        for (n, val, max_len, var, units) in [
            (Value::Object(None), data.clone(), 4, 1, 5),
            (name.clone(), Value::Object(None), 4, 1, 5),
            (name.clone(), data.clone(), -1, 1, 5),
            (name.clone(), data.clone(), 4, 4, 5),
            (name, data, 4, 1, 0),
        ] {
            let res = create_byte_array(
                &thread,
                Parameters::new(vec![
                    Value::Object(None),
                    n,
                    Value::Int(var),
                    Value::Int(units),
                    val,
                    Value::Int(max_len),
                ]),
            )
            .await;
            assert!(res.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_attach_validation_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert!(
            attach(
                &thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(9),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            attach_0(
                &thread,
                Parameters::new(vec![Value::Object(None), Value::Int(-999)]),
            )
            .await
            .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_attach_with_custom_counters() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let long_name = "custom.long".to_object(thread.as_ref()).await?;
        let bytes_name = "custom.bytes".to_object(thread.as_ref()).await?;
        let data = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![b'h'.cast_signed(), b'i'.cast_signed()]),
        )
        .await?;

        let _ = create_long(
            &thread,
            Parameters::new(vec![
                Value::Object(None),
                long_name,
                Value::Int(2),
                Value::Int(4),
                Value::Long(12_345),
            ]),
        )
        .await?;
        let _ = create_byte_array(
            &thread,
            Parameters::new(vec![
                Value::Object(None),
                bytes_name,
                Value::Int(1),
                Value::Int(5),
                data,
                Value::Int(8),
            ]),
        )
        .await?;
        let short_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![b'x'.cast_signed()]),
        )
        .await?;
        ManagementState::for_vm(vm.as_ref())?
            .perf_counters
            .write()
            .push(PerfCounterEntry {
                name: "custom.padded".to_string(),
                variability: 1,
                units: 5,
                is_long: false,
                max_length: 8,
                backing_array: short_arr,
            });

        let snap = attach(
            &thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await?;
        assert!(snap.is_some());

        let snap0 = attach_0(
            &thread,
            Parameters::new(vec![Value::Object(None), Value::Int(0)]),
        )
        .await?;
        assert!(snap0.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn test_attach_interpreted_mode() -> Result<()> {
        let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let class_path = ClassPath::from(&[cargo_manifest.join("..").join("classes")]);
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let config = ConfigurationBuilder::new()
            .class_path(class_path)
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .interpreted(true)
            .batch_compilation(false)
            .build()?;
        let vm = RistrettoVm::new(config).await?;
        let thread = if let Some(handle) = VM::thread_handles(vm.as_ref()).get(&1).await {
            handle.thread.clone()
        } else {
            let weak_vm = Arc::downgrade(&vm);
            VmThread::new(&weak_vm, 3)
        };
        let snap = attach_0(
            &thread,
            Parameters::new(vec![Value::Object(None), Value::Int(0)]),
        )
        .await?;
        assert!(snap.is_some());
        Ok(())
    }
}
