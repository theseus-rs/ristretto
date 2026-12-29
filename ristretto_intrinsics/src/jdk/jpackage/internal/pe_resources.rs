//! Pure-Rust helpers for Windows PE icon/version resources and path normalization used by
//! `jdk.jpackage.internal` intrinsics.

/// Standard Windows `VS_FIXEDFILEINFO` signature (`0xFEEF04BD`).
const VS_FFI_SIGNATURE: u32 = 0xFEEF_04BD;
/// Standard Windows `VS_FIXEDFILEINFO` structure version (`1.0`).
const VS_FFI_STRUCVERSION: u32 = 0x0001_0000;
/// `VS_FFI_FILEFLAGSMASK` (`0x3F`).
const VS_FFI_FILEFLAGSMASK: u32 = 0x0000_003F;
/// `VOS_NT_WINDOWS32` (`0x00040004`).
const VOS_NT_WINDOWS32: u32 = 0x0004_0004;
/// `VFT_APP` (`0x00000001`).
const VFT_APP: u32 = 0x0000_0001;
/// Size in bytes of `VS_FIXEDFILEINFO` (13 `u32` fields).
const VS_FIXEDFILEINFO_SIZE: u16 = 52;
/// US English language identifier (`MAKELANGID(LANG_ENGLISH, SUBLANG_ENGLISH_US)`).
pub const LANG_ENGLISH_US: u16 = 0x0409;
/// Unicode code page (`1200`).
const CODEPAGE_UNICODE: u16 = 0x04B0;

/// Parsed Windows `.ico` file ready for `RT_ICON` and `RT_GROUP_ICON` PE resource updates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedIcon {
    /// Serialized `GRPICONDIR` structure for `RT_GROUP_ICON`.
    pub group_dir: Vec<u8>,
    /// Individual icon images paired with their 1-based `RT_ICON` resource identifier.
    pub images: Vec<(u16, Vec<u8>)>,
}

/// Parses a Windows `.ico` binary payload into a `GRPICONDIR` header and per-entry `RT_ICON`
/// image blobs.
///
/// Returns `None` if the input is malformed, truncated, or contains no icon entries.
#[must_use]
pub fn parse_ico(data: &[u8]) -> Option<ParsedIcon> {
    if data.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([*data.first()?, *data.get(1)?]);
    let res_type = u16::from_le_bytes([*data.get(2)?, *data.get(3)?]);
    let count = u16::from_le_bytes([*data.get(4)?, *data.get(5)?]);
    if reserved != 0 || res_type != 1 || count == 0 {
        return None;
    }

    let count_usize = usize::from(count);
    let entries_end = 6usize.checked_add(count_usize.checked_mul(16)?)?;
    if data.len() < entries_end {
        return None;
    }

    let mut group_dir = Vec::with_capacity(6 + count_usize * 14);
    group_dir.extend_from_slice(&0u16.to_le_bytes());
    group_dir.extend_from_slice(&1u16.to_le_bytes());
    group_dir.extend_from_slice(&count.to_le_bytes());

    let mut images = Vec::with_capacity(count_usize);
    for index in 0..count_usize {
        let entry_offset = 6 + index * 16;
        let entry = data.get(entry_offset..entry_offset + 16)?;
        let bytes_in_res = u32::from_le_bytes([
            *entry.get(8)?,
            *entry.get(9)?,
            *entry.get(10)?,
            *entry.get(11)?,
        ]);
        let image_offset = u32::from_le_bytes([
            *entry.get(12)?,
            *entry.get(13)?,
            *entry.get(14)?,
            *entry.get(15)?,
        ]);
        let start = usize::try_from(image_offset).ok()?;
        let len = usize::try_from(bytes_in_res).ok()?;
        let end = start.checked_add(len)?;
        let image_bytes = data.get(start..end)?;
        let resource_id = u16::try_from(index + 1).ok()?;

        // GRPICONDIRENTRY is the first 12 bytes of ICONDIRENTRY followed by the 2-byte resource ID.
        group_dir.extend_from_slice(entry.get(..12)?);
        group_dir.extend_from_slice(&resource_id.to_le_bytes());
        images.push((resource_id, image_bytes.to_vec()));
    }

    Some(ParsedIcon { group_dir, images })
}

/// Parses a dotted version string (e.g. `"1.2.3.4"`) into `(most_significant, least_significant)`
/// 32-bit version words for `VS_FIXEDFILEINFO`.
#[must_use]
pub fn parse_fixed_version(version: &str) -> (u32, u32) {
    let mut parts = [0u16; 4];
    for (slot, segment) in parts.iter_mut().zip(version.split('.')) {
        if let Ok(parsed) = segment.trim().parse::<u16>() {
            *slot = parsed;
        }
    }
    let ms = (u32::from(parts[0]) << 16) | u32::from(parts[1]);
    let ls = (u32::from(parts[2]) << 16) | u32::from(parts[3]);
    (ms, ls)
}

struct FixedFileInfo {
    file_ver_high: u32,
    file_ver_low: u32,
    prod_ver_high: u32,
    prod_ver_low: u32,
    file_flags_mask: u32,
    file_flags: u32,
    file_os: u32,
    file_type: u32,
    file_subtype: u32,
    file_date_high: u32,
    file_date_low: u32,
}

fn extract_version_fields(pairs: &[(String, String)]) -> (FixedFileInfo, Vec<(&str, &str)>) {
    let mut file_version: Option<&str> = None;
    let mut product_version: Option<&str> = None;
    let mut fallback_file_version: Option<&str> = None;
    let mut fallback_product_version: Option<&str> = None;
    let mut file_flags_mask = VS_FFI_FILEFLAGSMASK;
    let mut file_flags = 0u32;
    let mut file_os = VOS_NT_WINDOWS32;
    let mut file_type = VFT_APP;
    let mut file_subtype = 0u32;
    let mut file_date_high = 0u32;
    let mut file_date_low = 0u32;
    let mut string_entries: Vec<(&str, &str)> = Vec::new();

    for (key, value) in pairs {
        match key.as_str() {
            "FIXEDFILEINFO_FileVersion" => file_version = Some(value.as_str()),
            "FIXEDFILEINFO_ProductVersion" => product_version = Some(value.as_str()),
            "FIXEDFILEINFO_FileFlagsMask" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_flags_mask = parsed;
                }
            }
            "FIXEDFILEINFO_FileFlags" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_flags = parsed;
                }
            }
            "FIXEDFILEINFO_FileOS" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_os = parsed;
                }
            }
            "FIXEDFILEINFO_FileType" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_type = parsed;
                }
            }
            "FIXEDFILEINFO_FileSubtype" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_subtype = parsed;
                }
            }
            "FIXEDFILEINFO_FileDateMS" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_date_high = parsed;
                }
            }
            "FIXEDFILEINFO_FileDateLS" => {
                if let Ok(parsed) = value.trim().parse::<u32>() {
                    file_date_low = parsed;
                }
            }
            other if other.starts_with("FIXEDFILEINFO_") => {}
            other => {
                if other == "FileVersion" {
                    fallback_file_version = Some(value.as_str());
                } else if other == "ProductVersion" {
                    fallback_product_version = Some(value.as_str());
                }
                string_entries.push((other, value.as_str()));
            }
        }
    }

    let (file_ver_high, file_ver_low) = file_version
        .or(fallback_file_version)
        .map_or((0, 0), parse_fixed_version);
    let (prod_ver_high, prod_ver_low) = product_version
        .or(fallback_product_version)
        .map_or((file_ver_high, file_ver_low), parse_fixed_version);

    (
        FixedFileInfo {
            file_ver_high,
            file_ver_low,
            prod_ver_high,
            prod_ver_low,
            file_flags_mask,
            file_flags,
            file_os,
            file_type,
            file_subtype,
            file_date_high,
            file_date_low,
        },
        string_entries,
    )
}

fn push_u16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_wide_null(buf: &mut Vec<u8>, text: &str) {
    for unit in text.encode_utf16() {
        push_u16(buf, unit);
    }
    push_u16(buf, 0);
}

fn align_4(buf: &mut Vec<u8>) {
    let rem = buf.len() % 4;
    if rem != 0 {
        buf.resize(buf.len() + (4 - rem), 0);
    }
}

fn patch_block_length(buf: &mut [u8], block_start: usize) -> Option<()> {
    let block_len = buf.len().checked_sub(block_start)?;
    let len_u16 = u16::try_from(block_len).ok()?;
    let bytes = len_u16.to_le_bytes();
    *buf.get_mut(block_start)? = bytes[0];
    *buf.get_mut(block_start + 1)? = bytes[1];
    Some(())
}

/// Builds a binary Windows `RT_VERSION` (`VS_VERSIONINFO`) resource block from key-value pairs
/// supplied by `jdk.jpackage.internal.ExecutableRebrander.versionSwap`.
///
/// Keys starting with `FIXEDFILEINFO_` populate `VS_FIXEDFILEINFO` and are excluded from the
/// `StringFileInfo` table. Returns `None` if the encoded block exceeds the 64 KiB `wLength` limit.
#[must_use]
pub fn build_version_info(pairs: &[(String, String)]) -> Option<Vec<u8>> {
    let (fixed, string_entries) = extract_version_fields(pairs);

    let mut buf = Vec::with_capacity(512);
    let root_start = buf.len();
    push_u16(&mut buf, 0); // wLength (patched at end)
    push_u16(&mut buf, VS_FIXEDFILEINFO_SIZE); // wValueLength (bytes)
    push_u16(&mut buf, 0); // wType = binary
    push_wide_null(&mut buf, "VS_VERSION_INFO");
    align_4(&mut buf);

    // VS_FIXEDFILEINFO (52 bytes)
    push_u32(&mut buf, VS_FFI_SIGNATURE);
    push_u32(&mut buf, VS_FFI_STRUCVERSION);
    push_u32(&mut buf, fixed.file_ver_high);
    push_u32(&mut buf, fixed.file_ver_low);
    push_u32(&mut buf, fixed.prod_ver_high);
    push_u32(&mut buf, fixed.prod_ver_low);
    push_u32(&mut buf, fixed.file_flags_mask);
    push_u32(&mut buf, fixed.file_flags);
    push_u32(&mut buf, fixed.file_os);
    push_u32(&mut buf, fixed.file_type);
    push_u32(&mut buf, fixed.file_subtype);
    push_u32(&mut buf, fixed.file_date_high);
    push_u32(&mut buf, fixed.file_date_low);

    // StringFileInfo block
    if !string_entries.is_empty() {
        align_4(&mut buf);
        let sfi_start = buf.len();
        push_u16(&mut buf, 0);
        push_u16(&mut buf, 0);
        push_u16(&mut buf, 1); // wType = text
        push_wide_null(&mut buf, "StringFileInfo");
        align_4(&mut buf);

        let table_start = buf.len();
        push_u16(&mut buf, 0);
        push_u16(&mut buf, 0);
        push_u16(&mut buf, 1);
        push_wide_null(&mut buf, "040904b0");

        for (key, value) in string_entries {
            align_4(&mut buf);
            let entry_start = buf.len();
            let value_units = u16::try_from(value.encode_utf16().count() + 1).ok()?;
            push_u16(&mut buf, 0);
            push_u16(&mut buf, value_units); // wValueLength in UTF-16 code units including NUL
            push_u16(&mut buf, 1); // wType = text
            push_wide_null(&mut buf, key);
            align_4(&mut buf);
            push_wide_null(&mut buf, value);
            patch_block_length(&mut buf, entry_start)?;
        }

        patch_block_length(&mut buf, table_start)?;
        patch_block_length(&mut buf, sfi_start)?;
    }

    // VarFileInfo block
    align_4(&mut buf);
    let vfi_start = buf.len();
    push_u16(&mut buf, 0);
    push_u16(&mut buf, 0);
    push_u16(&mut buf, 1);
    push_wide_null(&mut buf, "VarFileInfo");
    align_4(&mut buf);

    let var_start = buf.len();
    push_u16(&mut buf, 0);
    push_u16(&mut buf, 4); // wValueLength = 4 bytes (LANGID + CODEPAGE)
    push_u16(&mut buf, 0); // wType = binary
    push_wide_null(&mut buf, "Translation");
    align_4(&mut buf);
    push_u16(&mut buf, LANG_ENGLISH_US);
    push_u16(&mut buf, CODEPAGE_UNICODE);

    patch_block_length(&mut buf, var_start)?;
    patch_block_length(&mut buf, vfi_start)?;
    patch_block_length(&mut buf, root_start)?;
    Some(buf)
}

/// Normalizes a Windows path for case-insensitive comparison by trimming trailing path separators
/// unless the path denotes a root directory (`\` or `X:\`).
#[must_use]
pub fn normalize_windows_path(path: &str) -> String {
    let mut trimmed = path;
    while trimmed.len() > 1 {
        // Preserve drive root like "C:\".
        if trimmed.len() == 3 && trimmed.as_bytes().get(1) == Some(&b':') {
            break;
        }
        if let Some(next) = trimmed
            .strip_suffix('\\')
            .or_else(|| trimmed.strip_suffix('/'))
        {
            trimmed = next;
        } else {
            break;
        }
    }
    trimmed.replace('/', "\\").to_lowercase()
}

/// Compares two resolved Windows paths for case-insensitive equality after normalizing trailing
/// separators.
#[must_use]
pub fn paths_equal_windows(path1: &str, path2: &str) -> bool {
    normalize_windows_path(path1) == normalize_windows_path(path2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ico() -> Vec<u8> {
        let img1 = [0xAAu8, 0xBB, 0xCC, 0xDD];
        let img2 = [0x11u8, 0x22, 0x33];
        let offset1 = 6u32 + 2 * 16;
        let offset2 = offset1 + 4;
        let mut data = Vec::new();
        // ICONDIR
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes());
        // Entry 1
        data.extend_from_slice(&[16, 16, 0, 0]);
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&32u16.to_le_bytes());
        data.extend_from_slice(&4u32.to_le_bytes());
        data.extend_from_slice(&offset1.to_le_bytes());
        // Entry 2
        data.extend_from_slice(&[32, 32, 0, 0]);
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&32u16.to_le_bytes());
        data.extend_from_slice(&3u32.to_le_bytes());
        data.extend_from_slice(&offset2.to_le_bytes());
        // Image payloads
        data.extend_from_slice(&img1);
        data.extend_from_slice(&img2);
        data
    }

    #[test]
    fn test_parse_ico_valid() {
        let data = sample_ico();
        let parsed = parse_ico(&data).expect("valid ico");
        assert_eq!(parsed.images.len(), 2);
        assert_eq!(
            parsed.images.first(),
            Some(&(1, vec![0xAA, 0xBB, 0xCC, 0xDD]))
        );
        assert_eq!(parsed.images.get(1), Some(&(2, vec![0x11, 0x22, 0x33])));
        assert_eq!(parsed.group_dir.len(), 6 + 2 * 14);
        assert_eq!(
            parsed.group_dir.get(18..20),
            Some(1u16.to_le_bytes().as_slice())
        );
        assert_eq!(
            parsed.group_dir.get(32..34),
            Some(2u16.to_le_bytes().as_slice())
        );
    }

    #[test]
    fn test_parse_ico_invalid() {
        assert!(parse_ico(&[]).is_none());
        assert!(parse_ico(&[0, 0, 2, 0, 1, 0]).is_none());
        assert!(parse_ico(&[0, 0, 1, 0, 0, 0]).is_none());
        let mut truncated = sample_ico();
        truncated.pop();
        assert!(parse_ico(&truncated).is_none());
    }

    #[test]
    fn test_parse_fixed_version() {
        assert_eq!(parse_fixed_version("1.2.3.4"), (0x0001_0002, 0x0003_0004));
        assert_eq!(parse_fixed_version("17.0"), (0x0011_0000, 0));
    }

    #[test]
    fn test_build_version_info_layout() {
        let pairs = vec![
            (
                "FIXEDFILEINFO_FileVersion".to_string(),
                "1.2.3.4".to_string(),
            ),
            (
                "FIXEDFILEINFO_ProductVersion".to_string(),
                "5.6.7.8".to_string(),
            ),
            ("CompanyName".to_string(), "Acme".to_string()),
            ("FileDescription".to_string(), "Demo".to_string()),
        ];
        let blob = build_version_info(&pairs).expect("version info");
        let read_u16 = |offset: usize| -> u16 {
            let slice = blob.get(offset..offset + 2).expect("u16 bounds");
            let bytes: [u8; 2] = slice.try_into().expect("u16 array");
            u16::from_le_bytes(bytes)
        };
        let read_u32 = |offset: usize| -> u32 {
            let slice = blob.get(offset..offset + 4).expect("u32 bounds");
            let bytes: [u8; 4] = slice.try_into().expect("u32 array");
            u32::from_le_bytes(bytes)
        };
        assert_eq!(usize::from(read_u16(0)), blob.len());
        assert_eq!(read_u16(2), VS_FIXEDFILEINFO_SIZE);
        // VS_FIXEDFILEINFO starts at offset 40 (6 header + 32 "VS_VERSION_INFO\0" + 2 pad).
        assert_eq!(read_u32(40), VS_FFI_SIGNATURE);
        assert_eq!((read_u32(48), read_u32(52)), (0x0001_0002, 0x0003_0004));
        assert_eq!((read_u32(56), read_u32(60)), (0x0005_0006, 0x0007_0008));

        let tail = blob.get(blob.len() - 4..).expect("tail");
        assert_eq!(tail, &[0x09, 0x04, 0xB0, 0x04]);

        let fixed_wide: Vec<u8> = "FIXEDFILEINFO_"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(!blob.windows(fixed_wide.len()).any(|w| w == fixed_wide));
    }

    #[test]
    fn test_paths_equal_windows() {
        assert!(paths_equal_windows(
            r"C:\Program Files\App\",
            r"c:\program files\app"
        ));
        assert!(paths_equal_windows(r"C:\", r"c:\"));
        assert!(paths_equal_windows("C:/Foo/Bar/", r"C:\foo\bar"));
        assert!(!paths_equal_windows(r"C:\Foo", r"C:\Bar"));
        assert_eq!(normalize_windows_path("\\"), "\\");
        assert_eq!(normalize_windows_path(""), "");
        assert_eq!(normalize_windows_path("C:/"), r"c:\");
    }

    #[test]
    fn test_parse_ico_truncated_entries_and_fixed_version_non_numeric() {
        // Header claims 2 entries (needs 6 + 32 = 38 bytes), but payload is only 10 bytes.
        let short_entries = [0, 0, 1, 0, 2, 0, 0, 0, 0, 0];
        assert!(parse_ico(&short_entries).is_none());
        // Non-numeric segments fall back to 0.
        assert_eq!(
            parse_fixed_version("1.bad.3.nope"),
            (0x0001_0000, 0x0003_0000)
        );
    }

    #[test]
    fn test_build_version_info_all_fixed_fields_and_fallbacks() {
        let pairs = vec![
            ("FIXEDFILEINFO_FileFlagsMask".to_string(), "63".to_string()),
            ("FIXEDFILEINFO_FileFlags".to_string(), "3".to_string()),
            ("FIXEDFILEINFO_FileOS".to_string(), "4".to_string()),
            ("FIXEDFILEINFO_FileType".to_string(), "2".to_string()),
            ("FIXEDFILEINFO_FileSubtype".to_string(), "1".to_string()),
            ("FIXEDFILEINFO_FileDateMS".to_string(), "10".to_string()),
            ("FIXEDFILEINFO_FileDateLS".to_string(), "20".to_string()),
            (
                "FIXEDFILEINFO_UnknownKey".to_string(),
                "ignored".to_string(),
            ),
            ("FileVersion".to_string(), "2.3.4.5".to_string()),
            ("ProductVersion".to_string(), "6.7.8.9".to_string()),
        ];
        let blob = build_version_info(&pairs).expect("version info");
        let read_u32 = |offset: usize| -> u32 {
            let slice = blob.get(offset..offset + 4).expect("u32 bounds");
            let bytes: [u8; 4] = slice.try_into().expect("u32 array");
            u32::from_le_bytes(bytes)
        };
        assert_eq!((read_u32(48), read_u32(52)), (0x0002_0003, 0x0004_0005));
        assert_eq!((read_u32(56), read_u32(60)), (0x0006_0007, 0x0008_0009));
        assert_eq!(read_u32(64), 63);
        assert_eq!(read_u32(68), 3);
        assert_eq!(read_u32(72), 4);
        assert_eq!(read_u32(76), 2);
        assert_eq!(read_u32(80), 1);
        assert_eq!(read_u32(84), 10);
        assert_eq!(read_u32(88), 20);

        // Invalid numeric values keep defaults, empty pairs omit StringFileInfo.
        let invalid_pairs = vec![
            ("FIXEDFILEINFO_FileFlagsMask".to_string(), "x".to_string()),
            ("FIXEDFILEINFO_FileFlags".to_string(), "x".to_string()),
            ("FIXEDFILEINFO_FileOS".to_string(), "x".to_string()),
            ("FIXEDFILEINFO_FileType".to_string(), "x".to_string()),
            ("FIXEDFILEINFO_FileSubtype".to_string(), "x".to_string()),
            ("FIXEDFILEINFO_FileDateMS".to_string(), "x".to_string()),
            ("FIXEDFILEINFO_FileDateLS".to_string(), "x".to_string()),
        ];
        assert!(build_version_info(&invalid_pairs).is_some());
        assert!(build_version_info(&[]).is_some());

        // Block exceeding 64 KiB returns None.
        let huge = vec![("Huge".to_string(), "A".repeat(40_000))];
        assert!(build_version_info(&huge).is_none());
    }
}
