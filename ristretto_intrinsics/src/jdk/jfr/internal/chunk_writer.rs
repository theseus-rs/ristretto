//! JFR v2.0 binary chunk writer.
//!
//! Emits standard 68-byte big-endian chunk headers, schema-driven Checkpoint (`typeId = 1`)
//! constant-pool events linked backward via `deltaToNext`, Metadata (`typeId = 0`) events,
//! and supports both finalized disk chunks, live streaming flushes (`RecordingStream`), and
//! in-memory recording dumps (`setToDisk(false)`).

use crate::jdk::jfr::internal::leb128::{
    write_compressed_i32, write_compressed_i64, write_i64, write_sized_record, write_string,
    write_u64,
};
use crate::jdk::jfr::internal::metadata::{FieldSchema, MetadataSchema, TypeSchema};
#[cfg(not(target_family = "wasm"))]
use crate::jdk::jfr::internal::state::epoch_nanos_now;
use crate::jdk::jfr::internal::state::{
    ClassEntry, ClassLoaderEntry, ConstantPools, JfrInner, MethodEntry, ModuleEntry, PackageEntry,
    StackFrameEntry, StackTraceEntry, TICKS_PER_SECOND, ThreadEntry, ThreadGroupEntry,
};
#[cfg(not(target_family = "wasm"))]
use ristretto_types::Error::InternalError;
use ristretto_types::{NativeMemory, Result};
#[cfg(not(target_family = "wasm"))]
use std::fs::OpenOptions;
#[cfg(not(target_family = "wasm"))]
use std::io::{Seek, SeekFrom, Write};

/// Size of the JFR v2.0 binary chunk header in bytes.
pub const CHUNK_HEADER_SIZE: u64 = 68;

/// Chunk header `fileState` value indicating a finished, complete chunk.
pub const FILE_STATE_COMPLETE: u8 = 0;

/// Chunk header `fileState` sentinel written while atomically updating header fields.
pub const FILE_STATE_UPDATING: u8 = 0xFF;

/// Checkpoint event `checkpointType` flag for streaming flushes.
pub const CHECKPOINT_FLAG_FLUSH: u8 = 0x01;

/// Header bitmask bit 0: compressed integers (LEB128) enabled.
pub const FEATURE_COMPRESSED_INTEGERS: u8 = 0x01;

/// Header bitmask bit 1: final chunk in recording (`JVM.markChunkFinal()`).
pub const FEATURE_FINAL_CHUNK: u8 = 0x02;

/// Encodes the 68-byte big-endian JFR v2.0 chunk header.
#[must_use]
#[expect(clippy::too_many_arguments)]
pub fn encode_chunk_header(
    chunk_size: u64,
    constant_pool_offset: u64,
    metadata_offset: u64,
    chunk_start_nanos: i64,
    duration_nanos: i64,
    chunk_start_ticks: i64,
    file_state: u8,
    compressed_integers: bool,
    final_chunk: bool,
) -> [u8; 68] {
    let mut hdr = [0u8; 68];
    hdr[0..4].copy_from_slice(b"FLR\0");
    hdr[4..6].copy_from_slice(&2u16.to_be_bytes());
    hdr[6..8].copy_from_slice(&0u16.to_be_bytes());
    hdr[8..16].copy_from_slice(&chunk_size.to_be_bytes());
    hdr[16..24].copy_from_slice(&constant_pool_offset.to_be_bytes());
    hdr[24..32].copy_from_slice(&metadata_offset.to_be_bytes());
    hdr[32..40].copy_from_slice(&chunk_start_nanos.to_be_bytes());
    hdr[40..48].copy_from_slice(&duration_nanos.to_be_bytes());
    hdr[48..56].copy_from_slice(&chunk_start_ticks.to_be_bytes());
    hdr[56..64].copy_from_slice(&TICKS_PER_SECOND.to_be_bytes());
    hdr[64] = file_state;
    hdr[65] = 0;
    hdr[66] = 0;
    let mut features = 0u8;
    if compressed_integers {
        features |= FEATURE_COMPRESSED_INTEGERS;
    }
    if final_chunk {
        features |= FEATURE_FINAL_CHUNK;
    }
    hdr[67] = features;
    hdr
}

/// Encodes a Metadata (`typeId = 0`) record containing the raw `MetadataDescriptor` payload.
#[must_use]
pub fn encode_metadata_event(
    timestamp_ticks: i64,
    metadata_id: i64,
    raw_descriptor: &[u8],
    compressed: bool,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(32 + raw_descriptor.len());
    write_compressed_i64(&mut body, 0, compressed); // typeId = 0 (Metadata)
    write_compressed_i64(&mut body, timestamp_ticks, compressed);
    write_compressed_i64(&mut body, 0, compressed); // duration = 0
    write_compressed_i64(&mut body, metadata_id, compressed);
    body.extend_from_slice(raw_descriptor);

    let mut record = Vec::with_capacity(body.len() + 8);
    if compressed {
        write_sized_record(&mut record, &body);
    } else {
        let total = i32::try_from(4 + body.len()).unwrap_or(i32::MAX);
        record.extend_from_slice(&total.to_be_bytes());
        record.extend_from_slice(&body);
    }
    record
}

/// Encodes a Checkpoint (`typeId = 1`) constant-pool record using the exact field schemas parsed
/// from `MetadataDescriptor`.
///
/// `delta_to_next` is `0` for the first checkpoint in a chunk, or `(prev_cp_offset - this_cp_offset)`
/// (negative) so `ChunkParser.fillConstantPools` can walk backward across flush checkpoints.
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "serializes all 11 JFR constant pools in schema order into a single Checkpoint record"
)]
pub fn encode_checkpoint_event(
    timestamp_ticks: i64,
    delta_to_next: i64,
    checkpoint_type: u8,
    schema: &MetadataSchema,
    pools: &ConstantPools,
    compressed: bool,
) -> Vec<u8> {
    let mut encoded_pools: Vec<(i64, usize, Vec<u8>)> = Vec::with_capacity(11);

    // 1. java.lang.String
    if !pools.strings.is_empty()
        && let Some(ts) = schema.get("java.lang.String")
    {
        let mut buf = Vec::new();
        for (&id, text) in &pools.strings {
            write_compressed_i64(&mut buf, id, compressed);
            write_string(&mut buf, Some(text.as_str()));
        }
        encoded_pools.push((ts.id, pools.strings.len(), buf));
    }

    // 2. jdk.types.Symbol
    if !pools.symbols.is_empty()
        && let Some(ts) = schema.get("jdk.types.Symbol")
    {
        let mut buf = Vec::new();
        for (&id, sym) in &pools.symbols {
            write_compressed_i64(&mut buf, id, compressed);
            encode_symbol_fields(&mut buf, ts, sym);
        }
        encoded_pools.push((ts.id, pools.symbols.len(), buf));
    }

    // 3. jdk.types.ThreadGroup
    if !pools.thread_groups.is_empty()
        && let Some(ts) = schema.get("jdk.types.ThreadGroup")
    {
        let mut buf = Vec::new();
        for (&id, group) in &pools.thread_groups {
            write_compressed_i64(&mut buf, id, compressed);
            encode_thread_group_fields(&mut buf, ts, group, compressed);
        }
        encoded_pools.push((ts.id, pools.thread_groups.len(), buf));
    }

    // 4. java.lang.Thread
    if !pools.threads.is_empty()
        && let Some(ts) = schema.get("java.lang.Thread")
    {
        let mut buf = Vec::new();
        for (&id, thread_entry) in &pools.threads {
            write_compressed_i64(&mut buf, id, compressed);
            encode_thread_fields(&mut buf, ts, thread_entry, compressed);
        }
        encoded_pools.push((ts.id, pools.threads.len(), buf));
    }

    // 5. jdk.types.ClassLoader
    if !pools.class_loaders.is_empty()
        && let Some(ts) = schema.get("jdk.types.ClassLoader")
    {
        let mut buf = Vec::new();
        for (&id, cl) in &pools.class_loaders {
            write_compressed_i64(&mut buf, id, compressed);
            encode_class_loader_fields(&mut buf, ts, cl, compressed);
        }
        encoded_pools.push((ts.id, pools.class_loaders.len(), buf));
    }

    // 6. jdk.types.Module (Java 11+)
    if !pools.modules.is_empty()
        && let Some(ts) = schema.get("jdk.types.Module")
    {
        let mut buf = Vec::new();
        for (&id, module) in &pools.modules {
            write_compressed_i64(&mut buf, id, compressed);
            encode_module_fields(&mut buf, ts, module, compressed);
        }
        encoded_pools.push((ts.id, pools.modules.len(), buf));
    }

    // 7. jdk.types.Package
    if !pools.packages.is_empty()
        && let Some(ts) = schema.get("jdk.types.Package")
    {
        let mut buf = Vec::new();
        for (&id, pkg) in &pools.packages {
            write_compressed_i64(&mut buf, id, compressed);
            encode_package_fields(&mut buf, ts, pkg, compressed);
        }
        encoded_pools.push((ts.id, pools.packages.len(), buf));
    }

    // 8. java.lang.Class
    if !pools.classes.is_empty()
        && let Some(ts) = schema.get("java.lang.Class")
    {
        let mut buf = Vec::new();
        for (&id, cls) in &pools.classes {
            write_compressed_i64(&mut buf, id, compressed);
            encode_class_fields(&mut buf, ts, cls, compressed);
        }
        encoded_pools.push((ts.id, pools.classes.len(), buf));
    }

    // 9. jdk.types.Method
    if !pools.methods.is_empty()
        && let Some(ts) = schema.get("jdk.types.Method")
    {
        let mut buf = Vec::new();
        for (&id, method) in &pools.methods {
            write_compressed_i64(&mut buf, id, compressed);
            encode_method_fields(&mut buf, ts, method, compressed);
        }
        encoded_pools.push((ts.id, pools.methods.len(), buf));
    }

    // 10. jdk.types.FrameType
    if !pools.frame_types.is_empty()
        && let Some(ts) = schema.get("jdk.types.FrameType")
    {
        let mut buf = Vec::new();
        for (&id, desc) in &pools.frame_types {
            write_compressed_i64(&mut buf, id, compressed);
            encode_frame_type_fields(&mut buf, ts, desc);
        }
        encoded_pools.push((ts.id, pools.frame_types.len(), buf));
    }

    // 11. jdk.types.StackTrace
    if !pools.stack_traces.is_empty()
        && let Some(ts) = schema.get("jdk.types.StackTrace")
    {
        let frame_schema = schema.get("jdk.types.StackFrame");
        let mut buf = Vec::new();
        for (&id, trace) in &pools.stack_traces {
            write_compressed_i64(&mut buf, id, compressed);
            encode_stack_trace_fields(&mut buf, ts, frame_schema, trace, compressed);
        }
        encoded_pools.push((ts.id, pools.stack_traces.len(), buf));
    }

    let mut body = Vec::new();
    write_compressed_i64(&mut body, 1, compressed); // typeId = 1 (Checkpoint)
    write_compressed_i64(&mut body, timestamp_ticks, compressed);
    write_compressed_i64(&mut body, 0, compressed); // duration = 0
    write_compressed_i64(&mut body, delta_to_next, compressed);
    body.push(checkpoint_type);
    write_compressed_i32(
        &mut body,
        i32::try_from(encoded_pools.len()).unwrap_or(0),
        compressed,
    );

    for (pool_type_id, entry_count, pool_bytes) in encoded_pools {
        write_compressed_i64(&mut body, pool_type_id, compressed);
        write_compressed_i32(
            &mut body,
            i32::try_from(entry_count).unwrap_or(0),
            compressed,
        );
        body.extend_from_slice(&pool_bytes);
    }

    let mut record = Vec::with_capacity(body.len() + 8);
    if compressed {
        write_sized_record(&mut record, &body);
    } else {
        let total = i32::try_from(4 + body.len()).unwrap_or(i32::MAX);
        record.extend_from_slice(&total.to_be_bytes());
        record.extend_from_slice(&body);
    }
    record
}

/// Encodes a `jdk.DataLoss` event for bytes discarded by a Java event writer.
#[must_use]
pub fn encode_data_loss_event(
    schema: &TypeSchema,
    timestamp_ticks: i64,
    amount: i64,
    compressed: bool,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(32);
    write_compressed_i64(&mut body, schema.id, compressed);
    for field in &schema.fields {
        match field.name.as_str() {
            "startTime" => write_compressed_i64(&mut body, timestamp_ticks, compressed),
            "amount" => write_compressed_i64(&mut body, amount, compressed),
            // The Java writer reports an individual loss and has no global total.
            "total" => write_compressed_i64(&mut body, i64::MIN, compressed),
            _ => write_default_field(&mut body, field, compressed),
        }
    }
    let mut record = Vec::with_capacity(body.len() + 8);
    if compressed {
        write_sized_record(&mut record, &body);
    } else {
        let sz = i32::try_from(4 + body.len()).unwrap_or(i32::MAX);
        record.extend_from_slice(&sz.to_be_bytes());
        record.extend_from_slice(&body);
    }
    record
}

fn encode_symbol_fields(out: &mut Vec<u8>, ts: &TypeSchema, sym: &str) {
    if ts.fields.is_empty() {
        write_string(out, Some(sym));
        return;
    }
    for field in &ts.fields {
        match field.name.as_str() {
            "string" => write_string(out, Some(sym)),
            _ => write_default_field(out, field, true),
        }
    }
}

fn encode_thread_group_fields(
    out: &mut Vec<u8>,
    ts: &TypeSchema,
    group: &ThreadGroupEntry,
    compressed: bool,
) {
    for field in &ts.fields {
        match field.name.as_str() {
            "parent" => write_compressed_i64(out, group.parent_id, compressed),
            "name" => write_string(out, Some(group.name.as_str())),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_thread_fields(out: &mut Vec<u8>, ts: &TypeSchema, entry: &ThreadEntry, compressed: bool) {
    for field in &ts.fields {
        match field.name.as_str() {
            "osName" => write_string(out, Some(entry.os_name.as_str())),
            "osThreadId" => write_compressed_i64(out, entry.os_thread_id, compressed),
            "javaName" => write_string(out, Some(entry.java_name.as_str())),
            "javaThreadId" => write_compressed_i64(out, entry.java_thread_id, compressed),
            "group" => write_compressed_i64(out, entry.group_id, compressed),
            "virtual" => out.push(u8::from(entry.is_virtual)),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_class_loader_fields(
    out: &mut Vec<u8>,
    ts: &TypeSchema,
    cl: &ClassLoaderEntry,
    compressed: bool,
) {
    for field in &ts.fields {
        match field.name.as_str() {
            "type" => write_compressed_i64(out, cl.type_class_id, compressed),
            "name" => write_compressed_i64(out, cl.name_symbol_id, compressed),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_module_fields(
    out: &mut Vec<u8>,
    ts: &TypeSchema,
    module: &ModuleEntry,
    compressed: bool,
) {
    for field in &ts.fields {
        match field.name.as_str() {
            "name" => write_compressed_i64(out, module.name_symbol_id, compressed),
            "version" => write_compressed_i64(out, module.version_symbol_id, compressed),
            "location" => write_compressed_i64(out, module.location_symbol_id, compressed),
            "classLoader" => write_compressed_i64(out, module.class_loader_id, compressed),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_package_fields(out: &mut Vec<u8>, ts: &TypeSchema, pkg: &PackageEntry, compressed: bool) {
    for field in &ts.fields {
        match field.name.as_str() {
            "name" => write_compressed_i64(out, pkg.name_symbol_id, compressed),
            "module" => write_compressed_i64(out, pkg.module_id, compressed),
            "exported" => out.push(u8::from(pkg.exported)),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_class_fields(out: &mut Vec<u8>, ts: &TypeSchema, cls: &ClassEntry, compressed: bool) {
    for field in &ts.fields {
        match field.name.as_str() {
            "classLoader" => write_compressed_i64(out, cls.class_loader_id, compressed),
            "name" => write_compressed_i64(out, cls.name_symbol_id, compressed),
            "package" => write_compressed_i64(out, cls.package_id, compressed),
            "modifiers" => write_compressed_i32(out, cls.modifiers, compressed),
            "hidden" => out.push(u8::from(cls.hidden)),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_method_fields(
    out: &mut Vec<u8>,
    ts: &TypeSchema,
    method: &MethodEntry,
    compressed: bool,
) {
    for field in &ts.fields {
        match field.name.as_str() {
            "type" => write_compressed_i64(out, method.type_class_id, compressed),
            "name" => write_compressed_i64(out, method.name_symbol_id, compressed),
            "descriptor" => write_compressed_i64(out, method.descriptor_symbol_id, compressed),
            "modifiers" => write_compressed_i32(out, method.modifiers, compressed),
            "hidden" => out.push(u8::from(method.hidden)),
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_frame_type_fields(out: &mut Vec<u8>, ts: &TypeSchema, desc: &str) {
    if ts.fields.is_empty() {
        write_string(out, Some(desc));
        return;
    }
    for field in &ts.fields {
        match field.name.as_str() {
            "description" => write_string(out, Some(desc)),
            _ => write_default_field(out, field, true),
        }
    }
}

fn encode_stack_trace_fields(
    out: &mut Vec<u8>,
    ts: &TypeSchema,
    frame_schema: Option<&TypeSchema>,
    trace: &StackTraceEntry,
    compressed: bool,
) {
    for field in &ts.fields {
        match field.name.as_str() {
            "truncated" => out.push(u8::from(trace.truncated)),
            "frames" => {
                write_compressed_i32(
                    out,
                    i32::try_from(trace.frames.len()).unwrap_or(0),
                    compressed,
                );
                for frame in &trace.frames {
                    encode_stack_frame(out, frame_schema, frame, compressed);
                }
            }
            _ => write_default_field(out, field, compressed),
        }
    }
}

fn encode_stack_frame(
    out: &mut Vec<u8>,
    frame_schema: Option<&TypeSchema>,
    frame: &StackFrameEntry,
    compressed: bool,
) {
    if let Some(ts) = frame_schema {
        for field in &ts.fields {
            match field.name.as_str() {
                "method" => write_compressed_i64(out, frame.method_id, compressed),
                "lineNumber" => write_compressed_i32(out, frame.line_number, compressed),
                "bytecodeIndex" => write_compressed_i32(out, frame.bytecode_index, compressed),
                "type" => write_compressed_i64(out, frame.frame_type_id, compressed),
                _ => write_default_field(out, field, compressed),
            }
        }
    } else {
        write_compressed_i64(out, frame.method_id, compressed);
        write_compressed_i32(out, frame.line_number, compressed);
        write_compressed_i32(out, frame.bytecode_index, compressed);
        write_compressed_i64(out, frame.frame_type_id, compressed);
    }
}

fn write_default_field(out: &mut Vec<u8>, field: &FieldSchema, compressed: bool) {
    if field.is_array {
        write_compressed_i32(out, 0, compressed);
    } else if field.is_constant_pool {
        write_compressed_i64(out, 0, compressed);
    } else {
        // Zero byte is valid for boolean, byte, NULL string, and compressed 0.
        if compressed {
            write_u64(out, 0);
        } else {
            write_i64(out, 0);
        }
    }
}

/// Drains all committed event bytes from every thread's native `EventWriter` buffer into
/// `inner.chunk.pending_events`.
pub fn drain_all_thread_buffers(inner: &mut JfrInner, native_memory: &NativeMemory) {
    for buf in inner.thread_buffers.values_mut() {
        // On JDK 8/11/17, EventWriter.endEvent writes currentPosition into start_pos_slot_addr.
        let end_pos = if let Some(slot_addr) = buf.start_pos_slot_addr {
            native_memory.read_i64(slot_addr).unwrap_or(buf.drained_pos)
        } else {
            buf.committed_pos
        };
        let end_limit = buf
            .buffer_addr
            .saturating_add(i64::try_from(buf.capacity).unwrap_or(i64::MAX));
        let safe_end = end_pos.min(end_limit);
        if safe_end > buf.drained_pos {
            let len = usize::try_from(safe_end - buf.drained_pos).unwrap_or(0);
            if len > 0
                && let Some(bytes) = native_memory.try_read_bytes(buf.drained_pos, len)
            {
                inner.chunk.pending_events.extend_from_slice(&bytes);
            }
            buf.drained_pos = safe_end;
            if buf.committed_pos < safe_end {
                buf.committed_pos = safe_end;
            }
        }
    }
}

/// Opens a new chunk file on disk and writes the initial 68-byte header (`fileState = 1`).
///
/// # Errors
/// Returns an error if the output file cannot be created or written.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "chunk file I/O returns errors on native targets"
    )
)]
pub fn open_chunk_file(inner: &mut JfrInner, path: &str) -> Result<()> {
    inner.chunk.output_path = Some(path.to_string());
    inner.chunk.file_size = CHUNK_HEADER_SIZE;
    inner.chunk.last_cp_offset = 0;
    inner.chunk.last_metadata_offset = 0;
    inner.chunk.file_state_gen = 1;
    inner.metadata_dirty = true;

    #[cfg(not(target_family = "wasm"))]
    {
        if let Some(parent) = std::path::Path::new(path).parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(path)
            .map_err(|e| InternalError(format!("Failed to open JFR chunk '{path}': {e}")))?;
        let header = encode_chunk_header(
            CHUNK_HEADER_SIZE,
            0,
            0,
            inner.chunk_start_nanos,
            0,
            inner.chunk_start_ticks,
            1,
            inner.compressed_integers,
            false,
        );
        file.write_all(&header)
            .map_err(|e| InternalError(format!("Failed to write JFR chunk header: {e}")))?;
        file.flush()
            .map_err(|e| InternalError(format!("Failed to flush JFR chunk header: {e}")))?;
        inner.chunk.file = Some(file);
    }

    Ok(())
}

/// Flushes pending events, a streaming Flush Checkpoint, and Metadata (if dirty) to the open disk
/// chunk, then atomically updates the 68-byte chunk header so `RecordingStream` sees the new data.
///
/// # Errors
/// Returns an error if writing or seeking the active chunk file fails.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "chunk file I/O returns errors on native targets"
    )
)]
pub fn flush_chunk(inner: &mut JfrInner, native_memory: &NativeMemory) -> Result<()> {
    drain_all_thread_buffers(inner, native_memory);

    #[cfg(not(target_family = "wasm"))]
    {
        if inner.chunk.file.is_none() {
            return Ok(());
        }
        write_chunk_segment(inner, true)?;
    }

    Ok(())
}

/// Finalizes and closes the active disk chunk (`fileState = 0`, writing final Checkpoint and
/// Metadata if needed), and advances the chunk start timestamp monotonically.
///
/// # Errors
/// Returns an error if writing or finalizing the active chunk file fails.
#[cfg_attr(
    target_family = "wasm",
    expect(
        clippy::unnecessary_wraps,
        reason = "chunk file I/O returns errors on native targets"
    )
)]
pub fn finalize_chunk(inner: &mut JfrInner, native_memory: &NativeMemory) -> Result<()> {
    drain_all_thread_buffers(inner, native_memory);

    #[cfg(not(target_family = "wasm"))]
    {
        if inner.chunk.file.is_some() {
            write_chunk_segment(inner, false)?;
            inner.chunk.file = None;
        }
    }

    inner.chunk.output_path = None;
    inner.chunk.file_size = 0;
    inner.chunk.last_cp_offset = 0;
    inner.chunk.last_metadata_offset = 0;
    inner.chunk.file_state_gen = 0;
    inner.final_chunk = false;
    inner.advance_chunk_start_timestamps();

    // Flip JDK 8 StringPool epoch byte on chunk rotation.
    inner.epoch ^= 1;
    if let Some(epoch_addr) = inner.epoch_address {
        #[expect(clippy::cast_possible_wrap)]
        native_memory.write_i8(epoch_addr, inner.epoch as i8);
    }

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn write_chunk_segment(inner: &mut JfrInner, is_streaming_flush: bool) -> Result<()> {
    let now_ticks = inner.counter_time();
    let now_nanos = epoch_nanos_now();
    let duration_nanos = now_nanos.saturating_sub(inner.chunk_start_nanos).max(0);
    let compressed = inner.compressed_integers;

    // 1. Append pending event records.
    let events_bytes = std::mem::take(&mut inner.chunk.pending_events);
    let mut append_buf = Vec::with_capacity(events_bytes.len() + 4096);
    append_buf.extend_from_slice(&events_bytes);

    // 2. Append Checkpoint event (linked backward to previous checkpoint via signed deltaToNext).
    let this_cp_offset = inner.chunk.file_size + append_buf.len() as u64;
    let delta_to_next = if inner.chunk.last_cp_offset == 0 {
        0i64
    } else {
        i64::try_from(inner.chunk.last_cp_offset)
            .unwrap_or(0)
            .saturating_sub(i64::try_from(this_cp_offset).unwrap_or(0))
    };
    let cp_flags = if is_streaming_flush {
        CHECKPOINT_FLAG_FLUSH
    } else {
        0
    };
    let cp_record = encode_checkpoint_event(
        now_ticks,
        delta_to_next,
        cp_flags,
        &inner.metadata_schema,
        &inner.pools,
        compressed,
    );
    append_buf.extend_from_slice(&cp_record);
    inner.chunk.last_cp_offset = this_cp_offset;

    // 3. Append Metadata event if dirty or never written in this chunk.
    let need_metadata = inner.metadata_dirty || inner.chunk.last_metadata_offset == 0;
    if need_metadata && let Some(raw_metadata) = &inner.metadata_bytes {
        let this_meta_offset = inner.chunk.file_size + append_buf.len() as u64;
        let meta_id = inner.metadata_id.max(1);
        let meta_record = encode_metadata_event(now_ticks, meta_id, raw_metadata, compressed);
        append_buf.extend_from_slice(&meta_record);
        inner.chunk.last_metadata_offset = this_meta_offset;
        inner.metadata_dirty = false;
    }

    let new_file_size = inner.chunk.file_size + append_buf.len() as u64;
    let next_file_state = if is_streaming_flush {
        let next = inner.chunk.file_state_gen.wrapping_add(1);
        let clamped = if next == 0 || next >= 127 { 1 } else { next };
        inner.chunk.file_state_gen = clamped;
        clamped
    } else {
        FILE_STATE_COMPLETE
    };

    let Some(file) = inner.chunk.file.as_mut() else {
        return Ok(());
    };

    // Write appended records at end of file.
    file.seek(SeekFrom::Start(inner.chunk.file_size))
        .map_err(|e| InternalError(format!("Failed to seek JFR chunk: {e}")))?;
    file.write_all(&append_buf)
        .map_err(|e| InternalError(format!("Failed to write JFR chunk data: {e}")))?;
    file.flush()
        .map_err(|e| InternalError(format!("Failed to flush JFR chunk data: {e}")))?;

    // Atomic 2-phase chunk header refresh for concurrent RecordingStream readers:
    // phase 1: write UPDATING sentinel at byte 64.
    file.seek(SeekFrom::Start(64))
        .map_err(|e| InternalError(format!("Failed to seek JFR header state: {e}")))?;
    file.write_all(&[FILE_STATE_UPDATING])
        .map_err(|e| InternalError(format!("Failed to mark JFR header updating: {e}")))?;

    // phase 2: write full 68-byte updated header with final file_state.
    let header = encode_chunk_header(
        new_file_size,
        inner.chunk.last_cp_offset,
        inner.chunk.last_metadata_offset,
        inner.chunk_start_nanos,
        duration_nanos,
        inner.chunk_start_ticks,
        next_file_state,
        compressed,
        !is_streaming_flush && inner.final_chunk,
    );
    file.seek(SeekFrom::Start(0))
        .map_err(|e| InternalError(format!("Failed to seek JFR header start: {e}")))?;
    file.write_all(&header)
        .map_err(|e| InternalError(format!("Failed to update JFR chunk header: {e}")))?;
    file.flush()
        .map_err(|e| InternalError(format!("Failed to flush JFR chunk header: {e}")))?;

    inner.chunk.file_size = new_file_size;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jdk::jfr::internal::leb128::Reader;
    use crate::jdk::jfr::internal::metadata::FieldSchema;

    #[test]
    fn test_chunk_header_encoding() {
        let hdr = encode_chunk_header(1024, 256, 512, 1_000_000, 50_000, 42, 0, true, true);
        assert_eq!(&hdr[0..4], b"FLR\0");
        assert_eq!(u16::from_be_bytes([hdr[4], hdr[5]]), 2);
        assert_eq!(u16::from_be_bytes([hdr[6], hdr[7]]), 0);
        assert_eq!(u64::from_be_bytes(hdr[8..16].try_into().unwrap()), 1024);
        assert_eq!(u64::from_be_bytes(hdr[16..24].try_into().unwrap()), 256);
        assert_eq!(u64::from_be_bytes(hdr[24..32].try_into().unwrap()), 512);
        assert_eq!(
            i64::from_be_bytes(hdr[56..64].try_into().unwrap()),
            TICKS_PER_SECOND
        );
        assert_eq!(hdr[64], FILE_STATE_COMPLETE);
        assert_eq!(hdr[67], FEATURE_COMPRESSED_INTEGERS | FEATURE_FINAL_CHUNK);
    }

    #[test]
    fn test_checkpoint_and_metadata_records_exact_size() -> Result<()> {
        let mut schema = MetadataSchema::default();
        schema.types_by_name.insert(
            "java.lang.String".to_string(),
            TypeSchema {
                id: 321,
                name: "java.lang.String".to_string(),
                super_type: None,
                fields: vec![],
            },
        );
        schema.types_by_name.insert(
            "jdk.types.FrameType".to_string(),
            TypeSchema {
                id: 50,
                name: "jdk.types.FrameType".to_string(),
                super_type: None,
                fields: vec![FieldSchema {
                    name: "description".to_string(),
                    type_id: 321,
                    is_constant_pool: false,
                    is_array: false,
                }],
            },
        );
        let mut pools = ConstantPools::default();
        pools.strings.insert(1, "hello".to_string());

        let cp = encode_checkpoint_event(100, 0, CHECKPOINT_FLAG_FLUSH, &schema, &pools, true);
        let mut reader = Reader::new(&cp);
        let declared_size = usize::try_from(reader.read_u64()?)?;
        assert_eq!(declared_size, cp.len());
        assert_eq!(reader.read_u64()?, 1); // typeId = Checkpoint
        assert_eq!(reader.read_u64()?, 100); // timestamp
        assert_eq!(reader.read_u64()?, 0); // duration
        assert_eq!(reader.read_u64()?, 0); // deltaToNext
        assert_eq!(reader.read_u8()?, CHECKPOINT_FLAG_FLUSH);
        assert_eq!(reader.read_u32()?, 2); // String + FrameType pools

        let meta = encode_metadata_event(100, 1, &[1, 2, 3, 4], true);
        let mut mreader = Reader::new(&meta);
        assert_eq!(usize::try_from(mreader.read_u64()?)?, meta.len());
        assert_eq!(mreader.read_u64()?, 0); // typeId = Metadata
        Ok(())
    }

    fn field(name: &str, is_constant_pool: bool, is_array: bool) -> FieldSchema {
        FieldSchema {
            name: name.to_string(),
            type_id: 1,
            is_constant_pool,
            is_array,
        }
    }

    #[expect(clippy::too_many_lines)]
    fn full_schema_and_pools() -> (MetadataSchema, ConstantPools) {
        let mut schema = MetadataSchema::default();
        let types: &[(&str, i64, Vec<FieldSchema>)] = &[
            ("java.lang.String", 321, vec![]),
            (
                "jdk.types.Symbol",
                322,
                vec![field("string", false, false), field("extra", false, false)],
            ),
            (
                "jdk.types.ThreadGroup",
                323,
                vec![
                    field("parent", true, false),
                    field("name", false, false),
                    field("extra", true, false),
                ],
            ),
            (
                "java.lang.Thread",
                324,
                vec![
                    field("osName", false, false),
                    field("osThreadId", false, false),
                    field("javaName", false, false),
                    field("javaThreadId", false, false),
                    field("group", true, false),
                    field("virtual", false, false),
                    field("extra", false, true),
                ],
            ),
            (
                "jdk.types.ClassLoader",
                325,
                vec![
                    field("type", true, false),
                    field("name", true, false),
                    field("extra", false, false),
                ],
            ),
            (
                "jdk.types.Module",
                326,
                vec![
                    field("name", true, false),
                    field("version", true, false),
                    field("location", true, false),
                    field("classLoader", true, false),
                    field("extra", false, false),
                ],
            ),
            (
                "jdk.types.Package",
                327,
                vec![
                    field("name", true, false),
                    field("module", true, false),
                    field("exported", false, false),
                    field("extra", false, false),
                ],
            ),
            (
                "java.lang.Class",
                328,
                vec![
                    field("classLoader", true, false),
                    field("name", true, false),
                    field("package", true, false),
                    field("modifiers", false, false),
                    field("hidden", false, false),
                    field("extra", false, false),
                ],
            ),
            (
                "jdk.types.Method",
                329,
                vec![
                    field("type", true, false),
                    field("name", true, false),
                    field("descriptor", true, false),
                    field("modifiers", false, false),
                    field("hidden", false, false),
                    field("extra", false, false),
                ],
            ),
            (
                "jdk.types.FrameType",
                330,
                vec![
                    field("description", false, false),
                    field("extra", false, false),
                ],
            ),
            (
                "jdk.types.StackFrame",
                331,
                vec![
                    field("method", true, false),
                    field("lineNumber", false, false),
                    field("bytecodeIndex", false, false),
                    field("type", true, false),
                    field("extra", false, false),
                ],
            ),
            (
                "jdk.types.StackTrace",
                332,
                vec![
                    field("truncated", false, false),
                    field("frames", false, true),
                    field("extra", false, false),
                ],
            ),
        ];
        for (name, id, fields) in types {
            schema.types_by_name.insert(
                (*name).to_string(),
                TypeSchema {
                    id: *id,
                    name: (*name).to_string(),
                    super_type: None,
                    fields: fields.clone(),
                },
            );
        }

        let mut pools = ConstantPools::default();
        pools.strings.insert(1, "s1".to_string());
        let sym = pools.intern_symbol("sym1");
        let grp = pools.intern_thread_group(0, "main".to_string());
        pools.threads.insert(
            1,
            ThreadEntry {
                os_name: "main".to_string(),
                os_thread_id: 1,
                java_name: "main".to_string(),
                java_thread_id: 1,
                group_id: grp,
                is_virtual: false,
            },
        );
        let cl = pools.intern_class_loader(0, "app");
        let module = pools.intern_module("java.base", Some("21"), Some("jrt:/java.base"), cl);
        let pkg = pools.intern_package("java/lang", module, true);
        pools.classes.insert(
            501,
            ClassEntry {
                class_loader_id: cl,
                name_symbol_id: sym,
                package_id: pkg,
                modifiers: 1,
                hidden: false,
            },
        );
        let method = pools.intern_method(501, "run", "()V", 1, false);
        pools.intern_stack_trace(StackTraceEntry {
            truncated: false,
            frames: vec![StackFrameEntry {
                method_id: method,
                line_number: 10,
                bytecode_index: 2,
                frame_type_id: 1,
            }],
        });
        (schema, pools)
    }

    #[test]
    fn test_all_pools_compressed_uncompressed_and_data_loss() {
        let (mut schema, pools) = full_schema_and_pools();
        let cp_comp = encode_checkpoint_event(10, 0, 0, &schema, &pools, true);
        assert_ne!(cp_comp, [] as [u8; 0]);
        let cp_uncomp =
            encode_checkpoint_event(10, -50, CHECKPOINT_FLAG_FLUSH, &schema, &pools, false);
        assert!(cp_uncomp.len() > 4);
        let meta_uncomp = encode_metadata_event(10, 1, &[1, 2, 3], false);
        assert!(meta_uncomp.len() > 4);

        // Empty-field Symbol / FrameType and missing StackFrame schema fallbacks.
        schema
            .types_by_name
            .get_mut("jdk.types.Symbol")
            .expect("sym")
            .fields
            .clear();
        schema
            .types_by_name
            .get_mut("jdk.types.FrameType")
            .expect("ft")
            .fields
            .clear();
        schema.types_by_name.remove("jdk.types.StackFrame");
        let cp_fallback = encode_checkpoint_event(20, 0, 0, &schema, &pools, true);
        assert_ne!(cp_fallback, [] as [u8; 0]);

        // encode_data_loss_event (both compressed and uncompressed + unknown field).
        let dl_schema = TypeSchema {
            id: 77,
            name: "jdk.DataLoss".to_string(),
            super_type: None,
            fields: vec![
                field("startTime", false, false),
                field("amount", false, false),
                field("total", false, false),
                field("extra", false, false),
            ],
        };
        let dl_c = encode_data_loss_event(&dl_schema, 100, 256, true);
        let dl_u = encode_data_loss_event(&dl_schema, 100, 256, false);
        assert_ne!(dl_c, [] as [u8; 0]);
        assert!(dl_u.len() > 4);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_disk_chunk_lifecycle_drain_flush_and_finalize() -> Result<()> {
        let dir = tempfile::tempdir_in(crate::properties::host_temp_dir())?;
        let nested_path = dir.path().join("sub").join("recording.jfr");
        let path_str = nested_path.to_str().expect("utf8 path");
        let native_memory = NativeMemory::new();
        let (schema, pools) = full_schema_and_pools();

        let mut inner = JfrInner {
            metadata_schema: schema,
            pools,
            metadata_bytes: Some(vec![1, 2, 3, 4]),
            ..Default::default()
        };
        let epoch_addr = native_memory.allocate(8).expect("epoch");
        inner.epoch_address = Some(epoch_addr);

        // flush_chunk with no open file is a no-op.
        flush_chunk(&mut inner, &native_memory)?;

        // Register a legacy thread buffer (with start_pos_slot_addr) to exercise drain_all_thread_buffers.
        let buf_addr = native_memory.allocate(64).expect("buf");
        let slot_addr = native_memory.allocate(8).expect("slot");
        native_memory.write_bytes(buf_addr, b"EVTS");
        native_memory.write_i64(slot_addr, buf_addr + 4);
        inner.thread_buffers.insert(
            1,
            crate::jdk::jfr::internal::state::ThreadEventBuffer {
                buffer_addr: buf_addr,
                capacity: 64,
                committed_pos: buf_addr,
                drained_pos: buf_addr,
                start_pos_slot_addr: Some(slot_addr),
                writer_object: ristretto_classloader::Value::Object(None),
                java_tid: 1,
            },
        );

        open_chunk_file(&mut inner, path_str)?;
        // First streaming flush (delta_to_next == 0) + wrap file_state_gen at 126 -> 1.
        inner.chunk.file_state_gen = 126;
        flush_chunk(&mut inner, &native_memory)?;
        assert_eq!(inner.chunk.file_state_gen, 1);

        // Second streaming flush (delta_to_next < 0).
        inner.chunk.pending_events.extend_from_slice(b"MORE");
        flush_chunk(&mut inner, &native_memory)?;
        assert_eq!(inner.chunk.file_state_gen, 2);

        // Finalize with final_chunk = true and verify epoch flipped.
        inner.final_chunk = true;
        finalize_chunk(&mut inner, &native_memory)?;
        assert_eq!(inner.epoch, 1);
        assert_eq!(native_memory.read_i8(epoch_addr), Some(1));
        assert!(std::fs::metadata(&nested_path)?.len() > CHUNK_HEADER_SIZE);

        // Opening a directory as chunk file returns error.
        let dir_str = dir.path().to_str().expect("dir path");
        assert!(open_chunk_file(&mut inner, dir_str).is_err());

        native_memory.free(buf_addr);
        native_memory.free(slot_addr);
        native_memory.free(epoch_addr);
        Ok(())
    }
}
