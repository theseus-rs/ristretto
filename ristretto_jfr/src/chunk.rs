//! JFR v2 binary chunk header, chunk parser, and multi-chunk [`Recording`] container.

use crate::constant_pool::ConstantPools;
use crate::error::{Error, Result};
use crate::event::RecordedEvent;
use crate::leb128::BinaryReader;
use crate::metadata::{ContentType, Metadata};
use indexmap::IndexMap;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Magic 4-byte prefix of every JFR v2 chunk (`"FLR\0"`).
pub const CHUNK_MAGIC: &[u8; 4] = b"FLR\0";

/// Fixed size of the JFR v2 big-endian chunk header in bytes.
pub const CHUNK_HEADER_SIZE: usize = 68;

/// Chunk header `file_state` value indicating a complete, finalized chunk.
pub const FILE_STATE_COMPLETE: u8 = 0;

/// Feature flag bit 0: compressed LEB128 integers enabled.
pub const FEATURE_COMPRESSED_INTEGERS: u8 = 0x01;

/// Feature flag bit 1: final chunk in recording.
pub const FEATURE_FINAL_CHUNK: u8 = 0x02;

/// Decoded 68-byte big-endian JFR v2 chunk header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkHeader {
    /// JFR major format version (must be `2`).
    pub major_version: u16,
    /// JFR minor format version (e.g., `0` or `1`).
    pub minor_version: u16,
    /// Total byte length of this chunk, including the 68-byte header.
    pub chunk_size: u64,
    /// Byte offset from chunk start to the last Checkpoint (`typeId = 1`) event (`0` if none).
    pub constant_pool_offset: u64,
    /// Byte offset from chunk start to the last Metadata (`typeId = 0`) event (`0` if none).
    pub metadata_offset: u64,
    /// Chunk start time in nanoseconds since the Unix epoch.
    pub start_nanos: i64,
    /// Chunk duration in nanoseconds.
    pub duration_nanos: i64,
    /// Monotonic tick counter value at chunk start.
    pub start_ticks: i64,
    /// Monotonic clock frequency in ticks per second.
    pub ticks_per_second: i64,
    /// File state byte (`0` = complete, non-zero = live/updating).
    pub file_state: u8,
    /// Feature bitmask (`bit 0` = compressed integers, `bit 1` = final chunk).
    pub features: u8,
}

impl ChunkHeader {
    /// Parses a 68-byte big-endian JFR chunk header from `bytes`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidHeader`] if the buffer is too short, the magic bytes do not match
    /// `"FLR\0"`, the major version is not `2`, or `chunk_size` is smaller than 68 bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let Some(hdr) = bytes.get(..CHUNK_HEADER_SIZE) else {
            return Err(Error::InvalidHeader(format!(
                "expected at least {CHUNK_HEADER_SIZE} header bytes, found {}",
                bytes.len()
            )));
        };
        let mut reader = BinaryReader::new(hdr);
        let magic = reader.read_bytes(4)?;
        if magic != CHUNK_MAGIC {
            return Err(Error::InvalidHeader(
                "not a Flight Recorder file (missing FLR\\0 magic)".to_string(),
            ));
        }

        let major_version = reader.read_be_u16()?;
        let minor_version = reader.read_be_u16()?;
        if major_version != 2 {
            return Err(Error::InvalidHeader(format!(
                "unsupported JFR major version {major_version}.{minor_version} (expected 2.x)"
            )));
        }

        let chunk_size = reader.read_be_u64()?;
        if chunk_size < CHUNK_HEADER_SIZE as u64 {
            return Err(Error::InvalidHeader(format!(
                "invalid chunk size {chunk_size} (must be at least {CHUNK_HEADER_SIZE})"
            )));
        }

        let constant_pool_offset = reader.read_be_u64()?;
        let metadata_offset = reader.read_be_u64()?;
        let start_nanos = reader.read_be_u64()?.cast_signed();
        let duration_nanos = reader.read_be_u64()?.cast_signed();
        let start_ticks = reader.read_be_u64()?.cast_signed();
        let ticks_per_second = reader.read_be_u64()?.cast_signed();
        let file_state = reader.read_u8()?;
        let _pad1 = reader.read_u8()?;
        let _pad2 = reader.read_u8()?;
        let features = reader.read_u8()?;

        Ok(Self {
            major_version,
            minor_version,
            chunk_size,
            constant_pool_offset,
            metadata_offset,
            start_nanos,
            duration_nanos,
            start_ticks,
            ticks_per_second,
            file_state,
            features,
        })
    }

    /// Encodes this header back into its 68-byte big-endian wire representation.
    #[must_use]
    pub fn encode(&self) -> [u8; CHUNK_HEADER_SIZE] {
        let mut hdr = [0u8; CHUNK_HEADER_SIZE];
        hdr[0..4].copy_from_slice(CHUNK_MAGIC);
        hdr[4..6].copy_from_slice(&self.major_version.to_be_bytes());
        hdr[6..8].copy_from_slice(&self.minor_version.to_be_bytes());
        hdr[8..16].copy_from_slice(&self.chunk_size.to_be_bytes());
        hdr[16..24].copy_from_slice(&self.constant_pool_offset.to_be_bytes());
        hdr[24..32].copy_from_slice(&self.metadata_offset.to_be_bytes());
        hdr[32..40].copy_from_slice(&self.start_nanos.to_be_bytes());
        hdr[40..48].copy_from_slice(&self.duration_nanos.to_be_bytes());
        hdr[48..56].copy_from_slice(&self.start_ticks.to_be_bytes());
        hdr[56..64].copy_from_slice(&self.ticks_per_second.to_be_bytes());
        hdr[64] = self.file_state;
        hdr[65] = 0;
        hdr[66] = 0;
        hdr[67] = self.features;
        hdr
    }

    /// Returns `true` if integers inside this chunk use LEB128 compression.
    #[must_use]
    pub fn compressed_integers(&self) -> bool {
        (self.features & FEATURE_COMPRESSED_INTEGERS) != 0
    }

    /// Returns `true` if this chunk is marked as the final chunk in a recording.
    #[must_use]
    pub fn is_final_chunk(&self) -> bool {
        (self.features & FEATURE_FINAL_CHUNK) != 0
    }

    /// Converts a chunk clock tick timestamp into nanoseconds since the Unix epoch.
    #[must_use]
    pub fn ticks_to_epoch_nanos(&self, ticks: i64) -> i64 {
        let delta_ticks = i128::from(ticks) - i128::from(self.start_ticks);
        let tps = i128::from(self.ticks_per_second.max(1));
        let delta_nanos = (delta_ticks * 1_000_000_000) / tps;
        i64::try_from(i128::from(self.start_nanos) + delta_nanos).unwrap_or(self.start_nanos)
    }

    /// Converts a chunk clock tick duration into nanoseconds.
    #[must_use]
    pub fn ticks_to_duration_nanos(&self, ticks: i64) -> i64 {
        if ticks == i64::MAX || ticks == i64::MIN {
            return ticks;
        }
        let tps = i128::from(self.ticks_per_second.max(1));
        let nanos = (i128::from(ticks) * 1_000_000_000) / tps;
        i64::try_from(nanos).unwrap_or(i64::MAX)
    }
}

/// Raw record header located inside a JFR chunk body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawRecord<'a> {
    /// Byte offset of this record from the start of its chunk.
    pub offset: usize,
    /// Total byte length of this record (including size header).
    pub size: usize,
    /// Numeric type ID (`0` = Metadata, `1` = Checkpoint, `>= 2` = Event).
    pub type_id: i64,
    /// Offset where the record payload begins (immediately after `type_id`).
    pub payload_offset: usize,
    /// Complete raw bytes of this record (`chunk_bytes[offset..offset + size]`).
    pub raw_bytes: &'a [u8],
}

/// A parsed JFR chunk with its header, metadata, constant pools, and raw bytes.
#[derive(Clone, Debug)]
pub struct Chunk {
    /// Zero-based chunk index within the recording.
    pub index: usize,
    /// Parsed 68-byte chunk header.
    pub header: ChunkHeader,
    /// Parsed chunk metadata schema and locale region.
    pub metadata: Metadata,
    /// Constant pools assembled from all checkpoint records in this chunk.
    pub constant_pools: ConstantPools,
    /// Complete raw bytes of this chunk.
    raw: Vec<u8>,
}

impl Chunk {
    /// Parses a single JFR chunk from `raw` bytes.
    ///
    /// # Errors
    /// Returns an error if the header, metadata event, or checkpoint records are malformed.
    pub fn parse(raw: Vec<u8>, index: usize) -> Result<Self> {
        let header = ChunkHeader::parse(&raw)?;
        let expected_size = usize::try_from(header.chunk_size).map_err(|_| {
            Error::InvalidHeader("chunk size exceeds addressable memory".to_string())
        })?;
        let chunk_slice = raw.get(..expected_size).ok_or_else(|| {
            Error::UnexpectedEof(format!(
                "chunk {index} declares size {expected_size} bytes, but only {} bytes available",
                raw.len()
            ))
        })?;
        let compressed = header.compressed_integers();

        // 1. Parse metadata (from header.metadata_offset, falling back to scan if 0).
        let metadata = parse_chunk_metadata(chunk_slice, &header, compressed)?;

        // 2. Parse checkpoints (follow delta_to_next chain from header.constant_pool_offset,
        //    oldest -> newest, falling back to linear scan if constant_pool_offset == 0).
        let constant_pools = parse_chunk_checkpoints(chunk_slice, &header, &metadata, compressed)?;

        Ok(Self {
            index,
            header,
            metadata,
            constant_pools,
            raw,
        })
    }

    /// Returns the complete raw bytes of this chunk.
    #[must_use]
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw
    }

    /// Iterates over all raw records (Metadata, Checkpoint, and Event) in this chunk.
    ///
    /// # Errors
    /// Returns an error if any record size is zero or exceeds chunk bounds.
    pub fn raw_records(&self) -> Result<Vec<RawRecord<'_>>> {
        scan_raw_records(&self.raw, self.header.compressed_integers())
    }

    /// Decodes all recorded events (`typeId >= 2`) in this chunk in file order.
    ///
    /// # Errors
    /// Returns an error if any event record cannot be decoded against the chunk's metadata.
    pub fn events(&self) -> Result<Vec<RecordedEvent>> {
        let records = self.raw_records()?;
        let mut events = Vec::new();
        for rec in records {
            if rec.type_id <= 1 {
                continue;
            }
            events.push(self.decode_event_record(&rec)?);
        }
        Ok(events)
    }

    /// Decodes a single raw event record (`rec.type_id >= 2`).
    ///
    /// # Errors
    /// Returns an error if the type ID is unknown or field decoding fails.
    pub fn decode_event_record(&self, rec: &RawRecord<'_>) -> Result<RecordedEvent> {
        let compressed = self.header.compressed_integers();
        let Some(type_desc) = self.metadata.get_by_id(rec.type_id) else {
            return Err(Error::InvalidFormat(format!(
                "event record at offset {} references unknown type id {}",
                rec.offset, rec.type_id
            )));
        };

        let end = rec.offset + rec.size;
        let bounded = self.raw.get(..end).ok_or_else(|| {
            Error::UnexpectedEof(format!("record end {end} exceeds chunk bounds"))
        })?;
        let mut reader = BinaryReader::at(bounded, rec.payload_offset)?;
        let mut fields = IndexMap::with_capacity(type_desc.fields.len());
        let mut start_time_nanos = None;
        let mut duration_nanos = None;

        for field in &type_desc.fields {
            let value =
                self.constant_pools
                    .decode_field(&mut reader, field, &self.metadata, compressed)?;

            if field.name == "startTime"
                && let Some(raw_val) = value.as_i64()
            {
                start_time_nanos = Some(match field.content_type(&self.metadata) {
                    Some(ContentType::TimestampMillis) => raw_val.saturating_mul(1_000_000),
                    _ => self.header.ticks_to_epoch_nanos(raw_val),
                });
            } else if field.name == "duration"
                && let Some(raw_val) = value.as_i64()
            {
                duration_nanos = Some(match field.content_type(&self.metadata) {
                    Some(ContentType::TimespanNanos) => raw_val,
                    Some(ContentType::TimespanMicros) => raw_val.saturating_mul(1_000),
                    Some(ContentType::TimespanMillis) => raw_val.saturating_mul(1_000_000),
                    Some(ContentType::TimespanSeconds) => raw_val.saturating_mul(1_000_000_000),
                    _ => self.header.ticks_to_duration_nanos(raw_val),
                });
            }

            fields.insert(field.name.clone(), value);
        }

        Ok(RecordedEvent {
            type_id: rec.type_id,
            type_name: type_desc.name.clone(),
            byte_size: rec.size as u64,
            chunk_index: self.index,
            start_time_nanos,
            duration_nanos,
            fields,
        })
    }
}

/// A parsed JFR recording consisting of one or more concatenated [`Chunk`]s.
#[derive(Clone, Debug)]
pub struct Recording {
    chunks: Vec<Chunk>,
}

impl Recording {
    /// Opens and parses a JFR recording file from disk.
    ///
    /// # Errors
    /// Returns an error if the file cannot be read or contains invalid JFR chunks.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let bytes = fs::read(path.as_ref())?;
        Self::from_bytes(&bytes)
    }

    /// Parses a JFR recording from an in-memory byte slice.
    ///
    /// # Errors
    /// Returns an error if `bytes` is empty or any chunk is malformed.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.is_empty() {
            return Err(Error::InvalidHeader(
                "recording file is empty (0 bytes)".to_string(),
            ));
        }

        let mut chunks = Vec::new();
        let mut offset = 0usize;
        while offset < bytes.len() {
            let remaining = bytes.get(offset..).ok_or_else(|| {
                Error::UnexpectedEof(format!("chunk offset {offset} exceeds buffer"))
            })?;
            let header = ChunkHeader::parse(remaining)?;
            let chunk_size = usize::try_from(header.chunk_size).map_err(|_| {
                Error::InvalidHeader("chunk size exceeds addressable memory".to_string())
            })?;
            let end = offset
                .checked_add(chunk_size)
                .ok_or_else(|| Error::InvalidHeader("chunk offset overflow".to_string()))?;
            let slice = bytes.get(offset..end).ok_or_else(|| {
                Error::UnexpectedEof(format!(
                    "chunk {} extends to byte {end}, but file is only {} bytes",
                    chunks.len(),
                    bytes.len()
                ))
            })?;
            let chunk = Chunk::parse(slice.to_vec(), chunks.len())?;
            chunks.push(chunk);
            offset = end;
        }

        Ok(Self { chunks })
    }

    /// Returns all parsed chunks in file order.
    #[must_use]
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// Returns the merged metadata from the last chunk (or an empty [`Metadata`] if empty).
    #[must_use]
    pub fn metadata(&self) -> Option<&Metadata> {
        self.chunks.last().map(|c| &c.metadata)
    }

    /// Decodes all recorded events across every chunk in recording order.
    ///
    /// # Errors
    /// Returns an error if decoding any event fails.
    pub fn events(&self) -> Result<Vec<RecordedEvent>> {
        let mut all = Vec::new();
        for chunk in &self.chunks {
            all.extend(chunk.events()?);
        }
        Ok(all)
    }
}

/// Scans all top-level records in `chunk_bytes` starting immediately after the 68-byte header.
///
/// # Errors
/// Returns an error if any record has a zero size or extends past the end of `chunk_bytes`.
pub fn scan_raw_records(chunk_bytes: &[u8], compressed: bool) -> Result<Vec<RawRecord<'_>>> {
    let mut records = Vec::new();
    let mut pos = CHUNK_HEADER_SIZE;
    let end = chunk_bytes.len();

    while pos < end {
        let mut reader = BinaryReader::at(chunk_bytes, pos)?;
        let size = usize::try_from(reader.read_u32(compressed)?).map_err(|_| {
            Error::InvalidFormat(format!("record size exceeds usize at offset {pos}"))
        })?;
        if size == 0 {
            return Err(Error::InvalidFormat(format!(
                "zero-sized record at chunk offset {pos}"
            )));
        }
        let rec_end = pos
            .checked_add(size)
            .ok_or_else(|| Error::InvalidFormat(format!("record end overflow at offset {pos}")))?;
        if rec_end > end {
            return Err(Error::UnexpectedEof(format!(
                "record at offset {pos} has size {size}, exceeding chunk length {end}"
            )));
        }
        let type_id = reader.read_i64(compressed)?;
        let payload_offset = reader.position();
        if payload_offset > rec_end {
            return Err(Error::InvalidFormat(format!(
                "record header exceeds declared size {size} at offset {pos}"
            )));
        }
        let raw_bytes = chunk_bytes.get(pos..rec_end).ok_or_else(|| {
            Error::UnexpectedEof(format!(
                "record at offset {pos} has size {size}, exceeding chunk length {end}"
            ))
        })?;
        records.push(RawRecord {
            offset: pos,
            size,
            type_id,
            payload_offset,
            raw_bytes,
        });
        pos = rec_end;
    }

    Ok(records)
}

fn parse_chunk_metadata(
    chunk_bytes: &[u8],
    header: &ChunkHeader,
    compressed: bool,
) -> Result<Metadata> {
    let meta_offset = if header.metadata_offset > 0 {
        usize::try_from(header.metadata_offset)
            .map_err(|_| Error::InvalidMetadata("metadata offset exceeds usize".to_string()))?
    } else {
        // Fallback: find the last typeId == 0 record by scanning.
        let records = scan_raw_records(chunk_bytes, compressed)?;
        records
            .iter()
            .rev()
            .find(|r| r.type_id == 0)
            .map(|r| r.offset)
            .ok_or_else(|| {
                Error::InvalidMetadata("chunk does not contain a Metadata event".to_string())
            })?
    };

    let mut reader = BinaryReader::at(chunk_bytes, meta_offset)?;
    let size = usize::try_from(reader.read_u32(compressed)?)
        .map_err(|_| Error::InvalidMetadata("metadata record size exceeds usize".to_string()))?;
    let rec_end = meta_offset
        .checked_add(size)
        .filter(|&e| e <= chunk_bytes.len())
        .ok_or_else(|| {
            Error::InvalidMetadata(format!(
                "metadata record at offset {meta_offset} with size {size} exceeds chunk length {}",
                chunk_bytes.len()
            ))
        })?;
    let type_id = reader.read_i64(compressed)?;
    if type_id != 0 {
        return Err(Error::InvalidMetadata(format!(
            "expected metadata typeId 0 at offset {meta_offset}, found {type_id}"
        )));
    }
    let _timestamp = reader.read_i64(compressed)?;
    let _duration = reader.read_i64(compressed)?;
    let _metadata_id = reader.read_i64(compressed)?;

    let payload_start = reader.position();
    let payload = chunk_bytes.get(payload_start..rec_end).ok_or_else(|| {
        Error::InvalidMetadata("metadata payload exceeds record bounds".to_string())
    })?;
    Metadata::parse(payload, compressed)
}

fn parse_chunk_checkpoints(
    chunk_bytes: &[u8],
    header: &ChunkHeader,
    metadata: &Metadata,
    compressed: bool,
) -> Result<ConstantPools> {
    let mut pools = ConstantPools::default();

    if header.constant_pool_offset == 0 {
        // Fallback: scan for any Checkpoint records in forward order.
        let records = scan_raw_records(chunk_bytes, compressed)?;
        for rec in records {
            if rec.type_id == 1 {
                let slice = chunk_bytes
                    .get(..rec.offset + rec.size)
                    .ok_or_else(|| Error::UnexpectedEof("checkpoint exceeds chunk".to_string()))?;
                let mut reader = BinaryReader::at(slice, rec.payload_offset)?;
                let _ = pools.parse_checkpoint_body(&mut reader, metadata, compressed)?;
            }
        }
        return Ok(pools);
    }

    // Walk backward via `delta_to_next` starting at `header.constant_pool_offset`,
    // collecting offsets with cycle detection, then parse oldest -> newest so newer
    // checkpoints supersede earlier ones deterministically.
    let mut offsets = Vec::new();
    let mut visited = HashSet::new();
    let mut current = i64::try_from(header.constant_pool_offset)
        .map_err(|_| Error::InvalidFormat("constant pool offset overflows i64".to_string()))?;

    while current >= i64::try_from(CHUNK_HEADER_SIZE).unwrap_or(68) {
        let Ok(off) = usize::try_from(current) else {
            break;
        };
        if off >= chunk_bytes.len() || !visited.insert(off) {
            break;
        }
        let mut reader = BinaryReader::at(chunk_bytes, off)?;
        let _size = reader.read_u32(compressed)?;
        let type_id = reader.read_i64(compressed)?;
        if type_id != 1 {
            return Err(Error::InvalidFormat(format!(
                "expected checkpoint typeId 1 at offset {off}, found {type_id}"
            )));
        }
        let _timestamp = reader.read_i64(compressed)?;
        let _duration = reader.read_i64(compressed)?;
        let delta = reader.read_i64(compressed)?;
        offsets.push(off);
        if delta == 0 {
            break;
        }
        current = current.saturating_add(delta);
    }

    offsets.reverse();
    for off in offsets {
        let mut reader = BinaryReader::at(chunk_bytes, off)?;
        let size = usize::try_from(reader.read_u32(compressed)?).map_err(|_| {
            Error::InvalidFormat(format!("checkpoint size exceeds usize at offset {off}"))
        })?;
        let rec_end = off
            .checked_add(size)
            .filter(|&e| e <= chunk_bytes.len())
            .ok_or_else(|| {
                Error::InvalidFormat(format!(
                    "checkpoint at offset {off} with size {size} exceeds chunk bounds"
                ))
            })?;
        let _type_id = reader.read_i64(compressed)?;
        let slice = chunk_bytes
            .get(..rec_end)
            .ok_or_else(|| Error::UnexpectedEof("checkpoint exceeds chunk".to_string()))?;
        let mut bounded = BinaryReader::at(slice, reader.position())?;
        let _ = pools.parse_checkpoint_body(&mut bounded, metadata, compressed)?;
    }

    Ok(pools)
}
