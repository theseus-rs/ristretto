//! High-level recording operations: `summarize`, `assemble`, `disassemble`, and `scrub`.

use crate::chunk::{CHUNK_HEADER_SIZE, Chunk, ChunkHeader, Recording};
use crate::error::{Error, Result};
use crate::filter::ScrubFilter;
use crate::format::{EventTypeSummary, Summary};
use crate::leb128::{BinaryReader, write_i64, write_sized_record};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Computes aggregate summary statistics for `recording`.
///
/// # Errors
/// Returns an error if scanning records in any chunk fails.
pub fn summarize(recording: &Recording) -> Result<Summary> {
    let chunks = recording.chunks();
    let Some(first) = chunks.first() else {
        return Err(Error::InvalidFormat(
            "recording contains no chunks".to_string(),
        ));
    };

    let major_version = first.header.major_version;
    let minor_version = first.header.minor_version;
    let mut min_start = first.header.start_nanos;
    let mut total_duration = 0i64;
    let mut stats: HashMap<String, (u64, u64)> = HashMap::new();

    for chunk in chunks {
        min_start = min_start.min(chunk.header.start_nanos);
        total_duration = total_duration.saturating_add(chunk.header.duration_nanos.max(0));

        for event_type in chunk.metadata.event_types() {
            stats.entry(event_type.name.clone()).or_insert((0, 0));
        }

        for rec in chunk.raw_records()? {
            let name = match rec.type_id {
                0 => "jdk.Metadata".to_string(),
                1 => "jdk.Checkpoint".to_string(),
                other => chunk
                    .metadata
                    .type_name(other)
                    .map_or_else(|| format!("type#{other}"), ToString::to_string),
            };
            let entry = stats.entry(name).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += rec.size as u64;
        }
    }

    let mut event_types: Vec<EventTypeSummary> = stats
        .into_iter()
        .map(|(name, (count, size_bytes))| EventTypeSummary {
            name,
            count,
            size_bytes,
        })
        .collect();
    event_types.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    Ok(Summary {
        major_version,
        minor_version,
        chunk_count: chunks.len(),
        start_nanos: min_start,
        duration_nanos: total_duration,
        event_types,
    })
}

/// Result of assembling JFR chunk files from a disk repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssembleResult {
    /// Source chunk files included in the assembled recording in chronological order.
    pub source_files: Vec<PathBuf>,
    /// Output recording file path.
    pub output_file: PathBuf,
    /// Total bytes written to `output_file`.
    pub total_bytes: u64,
}

/// Assembles `.jfr` chunk files from `repository` into a single combined recording file at `output`.
///
/// # Errors
/// Returns an error if `repository` does not exist, contains no `.jfr` files, contains invalid
/// chunks, or if `output` already exists or cannot be written.
pub fn assemble(repository: &Path, output: &Path) -> Result<AssembleResult> {
    if !repository.exists() {
        return Err(Error::InvalidArgument(format!(
            "repository directory does not exist: {}",
            repository.display()
        )));
    }
    if !repository.is_dir() {
        return Err(Error::InvalidArgument(format!(
            "repository path is not a directory: {}",
            repository.display()
        )));
    }

    let mut candidates = Vec::new();
    collect_jfr_files(repository, &mut candidates)?;
    if candidates.is_empty() {
        return Err(Error::InvalidArgument(format!(
            "no *.jfr files found at {}",
            repository.display()
        )));
    }

    // Validate each candidate chunk and sort chronologically by chunk start time, then filename.
    let mut keyed: Vec<(i64, PathBuf, Vec<u8>)> = Vec::with_capacity(candidates.len());
    for path in candidates {
        let bytes = fs::read(&path)?;
        if bytes.is_empty() {
            continue;
        }
        let header = ChunkHeader::parse(&bytes)?;
        keyed.push((header.start_nanos, path, bytes));
    }
    if keyed.is_empty() {
        return Err(Error::InvalidArgument(format!(
            "no non-empty *.jfr chunk files found at {}",
            repository.display()
        )));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut out_file = File::create_new(output).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            Error::InvalidArgument(format!("file '{}' already exists", output.display()))
        } else {
            Error::Io(error)
        }
    })?;
    let mut total_bytes = 0u64;
    let mut source_files = Vec::with_capacity(keyed.len());
    for (_, path, bytes) in keyed {
        out_file.write_all(&bytes)?;
        total_bytes += bytes.len() as u64;
        source_files.push(path);
    }
    out_file.flush()?;

    Ok(AssembleResult {
        source_files,
        output_file: output.to_path_buf(),
        total_bytes,
    })
}

fn collect_jfr_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_jfr_files(&path, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("jfr"))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Options controlling [`disassemble`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisassembleOptions {
    /// Destination directory for disassembled chunk files.
    pub output_dir: PathBuf,
    /// Maximum number of chunks per output file (defaults to `5` when `max_size` is `None`).
    pub max_chunks: Option<usize>,
    /// Maximum byte size per output file.
    pub max_size: Option<u64>,
}

/// Information about a single disassembled output file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisassembledFile {
    /// Written file path.
    pub path: PathBuf,
    /// Number of bytes written.
    pub size_bytes: u64,
    /// Number of chunks included in this file.
    pub chunk_count: usize,
}

/// Result of disassembling a recording into smaller `.jfr` files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisassembleResult {
    /// Total chunks examined in the input recording.
    pub total_chunks: usize,
    /// Output files written.
    pub files: Vec<DisassembledFile>,
}

/// Splits `input` into smaller `.jfr` files in `options.output_dir`.
///
/// # Errors
/// Returns an error if the recording cannot be parsed, if the split parameters would not split
/// the recording into more than one file, or if any output file already exists or cannot be written.
pub fn disassemble(input: &Path, options: &DisassembleOptions) -> Result<DisassembleResult> {
    let recording = Recording::open(input)?;
    let chunks = recording.chunks();
    let total_chunks = chunks.len();

    let max_chunks = match (options.max_chunks, options.max_size) {
        (Some(0), _) => {
            return Err(Error::InvalidArgument(
                "max chunks must be at least 1".to_string(),
            ));
        }
        (Some(n), _) => Some(n),
        (None, None) => Some(5),
        (None, Some(_)) => None,
    };
    if options.max_size == Some(0) {
        return Err(Error::InvalidArgument(
            "max size must be greater than 0".to_string(),
        ));
    }

    // Partition chunks into groups respecting max_chunks and max_size.
    let mut groups: Vec<Vec<&Chunk>> = Vec::new();
    let mut current_group: Vec<&Chunk> = Vec::new();
    let mut current_bytes = 0u64;

    for chunk in chunks {
        let chunk_len = chunk.raw_bytes().len() as u64;
        let exceeds_chunks = max_chunks.is_some_and(|mc| current_group.len() >= mc);
        let exceeds_size = options
            .max_size
            .is_some_and(|ms| !current_group.is_empty() && current_bytes + chunk_len > ms);

        if exceeds_chunks || exceeds_size {
            groups.push(std::mem::take(&mut current_group));
            current_bytes = 0;
        }
        current_group.push(chunk);
        current_bytes += chunk_len;
    }
    if !current_group.is_empty() {
        groups.push(current_group);
    }

    if groups.len() <= 1 {
        if let Some(mc) = max_chunks
            && options.max_size.is_none()
        {
            return Err(Error::InvalidArgument(format!(
                "number of chunks in recording ({total_chunks}) doesn't exceed max chunks ({mc})"
            )));
        }
        return Err(Error::InvalidArgument(format!(
            "recording ({total_chunks} chunks) does not exceed disassemble limits"
        )));
    }

    fs::create_dir_all(&options.output_dir)?;
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let digits = (groups.len().saturating_sub(1)).to_string().len();

    let paths: Vec<_> = (0..groups.len())
        .map(|idx| {
            options
                .output_dir
                .join(format!("{stem}_{idx:0digits$}.jfr"))
        })
        .collect();
    for path in &paths {
        if path.try_exists()? {
            return Err(Error::InvalidArgument(format!(
                "can't create disassembled file {}, a file with that name already exist",
                std::path::absolute(path)?.display()
            )));
        }
    }

    let mut written = Vec::with_capacity(groups.len());
    for (group, path) in groups.iter().zip(paths) {
        let mut out_file = File::create_new(&path)?;
        let mut bytes_written = 0u64;
        for chunk in group {
            out_file.write_all(chunk.raw_bytes())?;
            bytes_written += chunk.raw_bytes().len() as u64;
        }
        out_file.flush()?;
        written.push(DisassembledFile {
            path,
            size_bytes: bytes_written,
            chunk_count: group.len(),
        });
    }

    Ok(DisassembleResult {
        total_chunks,
        files: written,
    })
}

/// Parses an `OpenJDK` size specification such as `"1000"`, `"10k"`, `"5M"`, `"1G"`, or `"250MB"`.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] if the size string is empty or malformed.
pub fn parse_byte_size(input: &str) -> Result<u64> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(Error::InvalidArgument("size cannot be empty".to_string()));
    }
    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (num_part, raw_unit) = trimmed.split_at(split_idx);
    let unit_part = raw_unit.trim().to_ascii_lowercase();
    let base: u64 = num_part
        .parse()
        .map_err(|_| Error::InvalidArgument(format!("invalid size: '{input}'")))?;
    let multiplier: u64 = match unit_part.as_str() {
        "" | "b" | "byte" | "bytes" => 1,
        "k" | "kb" => 1_024,
        "m" | "mb" => 1_024 * 1_024,
        "g" | "gb" => 1_024 * 1_024 * 1_024,
        _ => {
            return Err(Error::InvalidArgument(format!(
                "unknown size unit in '{input}'"
            )));
        }
    };
    base.checked_mul(multiplier)
        .ok_or_else(|| Error::InvalidArgument(format!("size overflow: '{input}'")))
}

/// Result of scrubbing a JFR recording.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrubResult {
    /// Total events retained across all chunks.
    pub kept_events: u64,
    /// Total events removed across all chunks.
    pub removed_events: u64,
    /// Map from event type name to `(removed_count, total_count)` for every type with >=1 removed.
    pub removed_by_type: BTreeMap<String, (u64, u64)>,
}

/// Filters events in a JFR recording file according to `filter` and writes a valid scrubbed
/// recording to `output`.
///
/// # Errors
/// Returns an error if reading, parsing, filtering, or writing the recording fails.
pub fn scrub(input: &Path, output: &Path, filter: &ScrubFilter) -> Result<ScrubResult> {
    let bytes = fs::read(input)?;
    let (scrubbed_bytes, result) = scrub_bytes(&bytes, filter)?;
    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, scrubbed_bytes)?;
    Ok(result)
}

/// Filters events in an in-memory JFR recording according to `filter`, returning valid rewritten
/// JFR bytes (preserving metadata, checkpoint chains, and updated chunk headers) and scrub stats.
///
/// # Errors
/// Returns an error if the input recording is malformed.
pub fn scrub_bytes(input: &[u8], filter: &ScrubFilter) -> Result<(Vec<u8>, ScrubResult)> {
    let recording = Recording::from_bytes(input)?;
    let mut output = Vec::with_capacity(input.len());
    let mut result = ScrubResult::default();
    let mut totals: BTreeMap<String, (u64, u64)> = BTreeMap::new();

    for chunk in recording.chunks() {
        let compressed = chunk.header.compressed_integers();
        let records = chunk.raw_records()?;

        let mut chunk_buf = Vec::with_capacity(chunk.raw_bytes().len());
        chunk_buf.resize(CHUNK_HEADER_SIZE, 0);

        let mut last_cp_offset: u64 = 0;
        let mut last_metadata_offset: u64 = 0;

        for rec in &records {
            match rec.type_id {
                0 => {
                    last_metadata_offset = chunk_buf.len() as u64;
                    chunk_buf.extend_from_slice(rec.raw_bytes);
                }
                1 => {
                    let this_cp_offset = chunk_buf.len() as u64;
                    let new_delta = if last_cp_offset == 0 {
                        0i64
                    } else {
                        i64::try_from(last_cp_offset)
                            .unwrap_or(0)
                            .saturating_sub(i64::try_from(this_cp_offset).unwrap_or(0))
                    };
                    let rewritten =
                        rewrite_checkpoint_record(rec.raw_bytes, new_delta, compressed)?;
                    chunk_buf.extend_from_slice(&rewritten);
                    last_cp_offset = this_cp_offset;
                }
                _ => {
                    let event = chunk.decode_event_record(rec)?;
                    let td = chunk.metadata.get_by_id(rec.type_id);
                    let entry = totals.entry(event.type_name.clone()).or_insert((0, 0));
                    entry.1 += 1;
                    if filter.should_keep(&event, td, &chunk.metadata) {
                        chunk_buf.extend_from_slice(rec.raw_bytes);
                        result.kept_events += 1;
                    } else {
                        entry.0 += 1;
                        result.removed_events += 1;
                    }
                }
            }
        }

        let mut new_header = chunk.header;
        new_header.chunk_size = chunk_buf.len() as u64;
        new_header.constant_pool_offset = last_cp_offset;
        new_header.metadata_offset = last_metadata_offset;
        let header_bytes = new_header.encode();
        if let Some(hdr_slot) = chunk_buf.get_mut(0..CHUNK_HEADER_SIZE) {
            hdr_slot.copy_from_slice(&header_bytes);
        }

        output.extend_from_slice(&chunk_buf);
    }

    for (name, (removed, total)) in totals {
        if removed > 0 {
            result.removed_by_type.insert(name, (removed, total));
        }
    }

    Ok((output, result))
}

/// Re-encodes a Checkpoint (`typeId = 1`) record with an updated `delta_to_next` offset while
/// preserving its timestamp, duration, checkpoint flags, and constant-pool payload verbatim.
fn rewrite_checkpoint_record(
    raw_record: &[u8],
    new_delta_to_next: i64,
    compressed: bool,
) -> Result<Vec<u8>> {
    let mut reader = BinaryReader::new(raw_record);
    let _old_size = reader.read_u32(compressed)?;
    let type_id = reader.read_i64(compressed)?;
    let timestamp = reader.read_i64(compressed)?;
    let duration = reader.read_i64(compressed)?;
    let _old_delta = reader.read_i64(compressed)?;
    let rest = raw_record.get(reader.position()..).unwrap_or(&[]);

    let mut body = Vec::with_capacity(32 + rest.len());
    write_i64(&mut body, type_id, compressed);
    write_i64(&mut body, timestamp, compressed);
    write_i64(&mut body, duration, compressed);
    write_i64(&mut body, new_delta_to_next, compressed);
    body.extend_from_slice(rest);

    let mut encoded = Vec::with_capacity(body.len() + 8);
    write_sized_record(&mut encoded, &body, compressed);
    Ok(encoded)
}

/// Computes `OpenJDK`'s default scrubbed output path (`<stem>-scrubbed.<ext>`).
#[must_use]
pub fn default_scrub_output_path(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let ext = input.extension().and_then(|s| s.to_str());
    let filename = match ext {
        Some(e) if !e.is_empty() => format!("{stem}-scrubbed.{e}"),
        _ => format!("{stem}-scrubbed.jfr"),
    };
    input.with_file_name(filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_byte_size() {
        assert_eq!(parse_byte_size("512").ok(), Some(512));
        assert_eq!(parse_byte_size("10k").ok(), Some(10 * 1024));
        assert_eq!(parse_byte_size("10KB").ok(), Some(10 * 1024));
        assert_eq!(parse_byte_size("5M").ok(), Some(5 * 1024 * 1024));
        assert_eq!(parse_byte_size("2GB").ok(), Some(2 * 1024 * 1024 * 1024));
        assert!(parse_byte_size("").is_err());
        assert!(parse_byte_size("MB").is_err());
        assert!(parse_byte_size("10XB").is_err());
        assert!(parse_byte_size("99999999999999999GB").is_err());
    }

    #[test]
    fn test_default_scrub_output_path() {
        assert_eq!(
            default_scrub_output_path(Path::new("/tmp/app.jfr")),
            PathBuf::from("/tmp/app-scrubbed.jfr")
        );
        assert_eq!(
            default_scrub_output_path(Path::new("recording.jfr")),
            PathBuf::from("recording-scrubbed.jfr")
        );
        assert_eq!(
            default_scrub_output_path(Path::new("/tmp/recording")),
            PathBuf::from("/tmp/recording-scrubbed.jfr")
        );
    }
}
