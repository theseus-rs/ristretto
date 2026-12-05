//! Pure-Rust font parsing, scaling, rasterization, `OpenType` text shaping, and OS font discovery
//! engine backing `sun.font.*` and `sun.awt.Win32FontManager` intrinsics.

#![forbid(unsafe_code)]

use crate::sun::font::strikecache;
use ahash::AHashMap;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classloader::{Object, Reference, Value};
use ristretto_types::{Result, Thread, VM};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::shape::{Direction, ShapeContext};
use swash::text::cluster::{CharCluster, Parser, Token};
use swash::text::{Codepoint, Script};
use swash::zeno::{Command, Format, PathData, Transform, Vector};
use swash::{FontDataRef, FontRef, StringId, TableProvider, Tag, tag_from_bytes};

/// Non-zero sentinel handle returned by `NullFontScaler.getNullScalerContext()` and
/// `NativeStrike.createNullScalerContext()`.
pub(crate) const NULL_SCALER_CONTEXT_HANDLE: i64 = 1;

/// `Java2D` invisible glyph sentinel IDs.
pub(crate) const INVISIBLE_GLYPH_ID: u32 = 0xFFFF;
pub(crate) const INVISIBLE_GLYPH_THRESHOLD: i32 = 0xFFFE;

/// `SunHints.INTVAL_TEXT_ANTIALIAS_*` constants.
pub(crate) const AA_OFF: i32 = 1;
pub(crate) const AA_ON: i32 = 2;
pub(crate) const AA_LCD_HRGB: i32 = 4;
pub(crate) const AA_LCD_HBGR: i32 = 5;
pub(crate) const AA_LCD_VRGB: i32 = 6;
pub(crate) const AA_LCD_VBGR: i32 = 7;

/// `SunHints.INTVAL_FRACTIONALMETRICS_OFF`.
pub(crate) const FM_OFF: i32 = 1;

/// `Path2D` segment type constants.
const SEG_MOVETO: i8 = 0;
const SEG_LINETO: i8 = 1;
const SEG_QUADTO: i8 = 2;
const SEG_CUBICTO: i8 = 3;
const SEG_CLOSE: i8 = 4;
const WIND_NON_ZERO: i32 = 1;

/// Identity 2x2 matrix `[m00, m10, m01, m11]`.
pub(crate) const IDENTITY_2X2: [f64; 4] = [1.0, 0.0, 0.0, 1.0];

/// Parsed metadata for a font face discovered on disk.
#[expect(clippy::struct_excessive_bools)]
#[derive(Clone, Debug)]
pub(crate) struct DiscoveredFace {
    pub path: PathBuf,
    pub face_index: u32,
    pub family_name: String,
    pub style_name: String,
    pub full_name: String,
    pub ps_name: String,
    pub weight_class: u16,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_fixed_pitch: bool,
    pub is_serif: bool,
    pub is_sans: bool,
}

/// Lazily populated catalog of OS-installed fonts.
#[derive(Clone, Debug, Default)]
pub(crate) struct OsFontCatalog {
    pub faces: Vec<DiscoveredFace>,
}

impl OsFontCatalog {
    /// Scans standard OS font directories and indexes all `.ttf`, `.otf`, and `.ttc` faces.
    #[must_use]
    pub(crate) fn scan(java_home: Option<&Path>) -> Self {
        #[cfg(target_family = "wasm")]
        {
            let _ = java_home;
            Self::default()
        }
        #[cfg(not(target_family = "wasm"))]
        {
            static GLOBAL_OS_FONTS: OnceLock<Vec<DiscoveredFace>> = OnceLock::new();
            let mut faces = GLOBAL_OS_FONTS
                .get_or_init(|| scan_font_roots(os_font_roots()))
                .clone();
            if let Some(home) = java_home {
                let extra_roots = vec![
                    home.join("lib").join("fonts"),
                    home.join("jre").join("lib").join("fonts"),
                ];
                faces.extend(scan_font_roots(extra_roots));
            }
            Self { faces }
        }
    }
}

#[cfg(not(target_family = "wasm"))]
fn scan_font_roots(roots: Vec<PathBuf>) -> Vec<DiscoveredFace> {
    let mut faces = Vec::new();
    let mut seen_paths = ahash::AHashSet::new();
    let mut stack = roots;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !(ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("otf")
                || ext.eq_ignore_ascii_case("ttc")
                || ext.eq_ignore_ascii_case("otc"))
            {
                continue;
            }
            if !seen_paths.insert(path.clone()) {
                continue;
            }
            faces.extend(inspect_font_file(&path));
        }
    }
    faces
}

#[cfg(not(target_family = "wasm"))]
fn os_font_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(target_os = "macos")]
    {
        roots.push(PathBuf::from("/System/Library/Fonts"));
        roots.push(PathBuf::from("/Library/Fonts"));
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join("Library").join("Fonts"));
        }
    }
    #[cfg(all(target_family = "unix", not(target_os = "macos")))]
    {
        roots.push(PathBuf::from("/usr/share/fonts"));
        roots.push(PathBuf::from("/usr/local/share/fonts"));
        if let Some(home) = dirs::home_dir() {
            roots.push(home.join(".local").join("share").join("fonts"));
            roots.push(home.join(".fonts"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let system_root = std::env::var("SystemRoot")
            .or_else(|_| std::env::var("WINDIR"))
            .unwrap_or_else(|_| "C:\\Windows".to_string());
        roots.push(PathBuf::from(system_root).join("Fonts"));
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            roots.push(
                PathBuf::from(local_app_data)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts"),
            );
        }
    }
    roots
}

/// Parses all face metadata entries from a font file (`.ttf`, `.otf`, `.ttc`, `.otc`) on disk
/// by reading only the SFNT/TTC table directories and metadata tables (`OS/2`, `head`, `name`,
/// `post`), avoiding loading large glyph tables into memory during catalog discovery.
#[cfg(not(target_family = "wasm"))]
#[expect(clippy::too_many_lines)]
#[must_use]
pub(crate) fn inspect_font_file(path: &Path) -> Vec<DiscoveredFace> {
    use std::io::{Read, Seek, SeekFrom};

    const METADATA_TAGS: &[[u8; 4]] = &[*b"OS/2", *b"head", *b"name", *b"post"];
    const MAX_TABLE_BYTES: usize = 2 * 1024 * 1024;
    const MAX_TTC_FACES: usize = 256;

    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut header = [0u8; 12];
    if file.read_exact(&mut header).is_err() {
        return Vec::new();
    }

    let face_offsets: Vec<u64> = if &header[0..4] == b"ttcf" {
        let num_fonts = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        let count = usize::try_from(num_fonts).unwrap_or(0).min(MAX_TTC_FACES);
        let mut raw = vec![0u8; count.saturating_mul(4)];
        if file.read_exact(&mut raw).is_err() {
            return Vec::new();
        }
        raw.as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                u64::from(u32::from_be_bytes([
                    c.first().copied().unwrap_or(0),
                    c.get(1).copied().unwrap_or(0),
                    c.get(2).copied().unwrap_or(0),
                    c.get(3).copied().unwrap_or(0),
                ]))
            })
            .collect()
    } else {
        vec![0u64]
    };

    let mut result = Vec::with_capacity(face_offsets.len());
    for (idx, face_offset) in face_offsets.into_iter().enumerate() {
        let Ok(face_index) = u32::try_from(idx) else {
            break;
        };
        if file.seek(SeekFrom::Start(face_offset)).is_err() {
            continue;
        }
        let mut sfnt_hdr = [0u8; 12];
        if file.read_exact(&mut sfnt_hdr).is_err() {
            continue;
        }
        let num_tables = usize::from(u16::from_be_bytes([sfnt_hdr[4], sfnt_hdr[5]]));
        if num_tables == 0 || num_tables > 512 {
            continue;
        }
        let mut records = vec![0u8; num_tables.saturating_mul(16)];
        if file.read_exact(&mut records).is_err() {
            continue;
        }

        let mut picked: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(METADATA_TAGS.len());
        for rec in records.as_chunks::<16>().0 {
            let tag = [
                rec.first().copied().unwrap_or(0),
                rec.get(1).copied().unwrap_or(0),
                rec.get(2).copied().unwrap_or(0),
                rec.get(3).copied().unwrap_or(0),
            ];
            if !METADATA_TAGS.contains(&tag) {
                continue;
            }
            let offset = u64::from(u32::from_be_bytes([
                rec.get(8).copied().unwrap_or(0),
                rec.get(9).copied().unwrap_or(0),
                rec.get(10).copied().unwrap_or(0),
                rec.get(11).copied().unwrap_or(0),
            ]));
            let length = usize::try_from(u32::from_be_bytes([
                rec.get(12).copied().unwrap_or(0),
                rec.get(13).copied().unwrap_or(0),
                rec.get(14).copied().unwrap_or(0),
                rec.get(15).copied().unwrap_or(0),
            ]))
            .unwrap_or(0);
            if length == 0 || length > MAX_TABLE_BYTES {
                continue;
            }
            if file.seek(SeekFrom::Start(offset)).is_err() {
                continue;
            }
            let mut table_bytes = vec![0u8; length];
            if file.read_exact(&mut table_bytes).is_err() {
                continue;
            }
            picked.push((tag, table_bytes));
        }

        if picked.is_empty() {
            continue;
        }
        picked.sort_by_key(|(tag, _)| *tag);
        let Ok(picked_count) = u16::try_from(picked.len()) else {
            continue;
        };
        let dir_size = 12usize + picked.len() * 16;
        let total_size: usize = dir_size
            + picked
                .iter()
                .map(|(_, data)| (data.len() + 3) & !3)
                .sum::<usize>();
        let mut mini_sfnt = Vec::with_capacity(total_size);
        // Minimal SFNT header preserving the original sfntVersion bytes.
        mini_sfnt.extend_from_slice(&sfnt_hdr[0..4]);
        mini_sfnt.extend_from_slice(&picked_count.to_be_bytes());
        mini_sfnt.extend_from_slice(&[0u8; 6]);
        let mut cur_offset = dir_size;
        for (tag, data) in &picked {
            mini_sfnt.extend_from_slice(tag);
            mini_sfnt.extend_from_slice(&0u32.to_be_bytes());
            let off_u32 = u32::try_from(cur_offset).unwrap_or(0);
            let len_u32 = u32::try_from(data.len()).unwrap_or(0);
            mini_sfnt.extend_from_slice(&off_u32.to_be_bytes());
            mini_sfnt.extend_from_slice(&len_u32.to_be_bytes());
            cur_offset += (data.len() + 3) & !3;
        }
        for (_, data) in &picked {
            mini_sfnt.extend_from_slice(data);
            let pad = (4 - (data.len() & 3)) & 3;
            mini_sfnt.resize(mini_sfnt.len() + pad, 0);
        }

        let Some(font_ref) = FontRef::from_index(&mini_sfnt, 0) else {
            continue;
        };
        let meta = extract_face_metadata(&font_ref);
        if meta.family_name.is_empty() && meta.full_name.is_empty() {
            continue;
        }
        let family_name = if meta.family_name.is_empty() {
            meta.full_name.clone()
        } else {
            meta.family_name
        };
        let full_name = if meta.full_name.is_empty() {
            family_name.clone()
        } else {
            meta.full_name
        };
        result.push(DiscoveredFace {
            path: path.to_path_buf(),
            face_index,
            family_name,
            style_name: meta.style_name,
            full_name,
            ps_name: meta.ps_name,
            weight_class: meta.weight_class,
            is_bold: meta.is_bold,
            is_italic: meta.is_italic,
            is_fixed_pitch: meta.is_fixed_pitch,
            is_serif: meta.is_serif,
            is_sans: meta.is_sans,
        });
    }
    result
}

/// Parses all face metadata entries from raw SFNT / TTC bytes.
#[must_use]
pub(crate) fn inspect_font_bytes(path: &Path, bytes: &[u8]) -> Vec<DiscoveredFace> {
    let Some(data_ref) = FontDataRef::new(bytes) else {
        return Vec::new();
    };
    let mut result = Vec::with_capacity(data_ref.len());
    for (idx, font_ref) in data_ref.fonts().enumerate() {
        let Ok(face_index) = u32::try_from(idx) else {
            break;
        };
        let meta = extract_face_metadata(&font_ref);
        if meta.family_name.is_empty() && meta.full_name.is_empty() {
            continue;
        }
        let family_name = if meta.family_name.is_empty() {
            meta.full_name.clone()
        } else {
            meta.family_name
        };
        let full_name = if meta.full_name.is_empty() {
            family_name.clone()
        } else {
            meta.full_name
        };
        result.push(DiscoveredFace {
            path: path.to_path_buf(),
            face_index,
            family_name,
            style_name: meta.style_name,
            full_name,
            ps_name: meta.ps_name,
            weight_class: meta.weight_class,
            is_bold: meta.is_bold,
            is_italic: meta.is_italic,
            is_fixed_pitch: meta.is_fixed_pitch,
            is_serif: meta.is_serif,
            is_sans: meta.is_sans,
        });
    }
    result
}

/// Loaded font face backed by shared immutable font bytes.
pub(crate) struct FontFace {
    pub data: Arc<[u8]>,
    pub face_index: u32,
    pub units_per_em: u16,
    pub num_glyphs: u16,
    pub weight_class: u16,
    pub width_class: u16,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_fixed_pitch: bool,
    pub ascent_units: f32,
    pub descent_units: f32,
    pub leading_units: f32,
    pub max_advance_units: f32,
    pub family_name: String,
    pub style_name: String,
    pub full_name: String,
    pub ps_name: String,
}

impl fmt::Debug for FontFace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontFace")
            .field("face_index", &self.face_index)
            .field("units_per_em", &self.units_per_em)
            .field("num_glyphs", &self.num_glyphs)
            .field("full_name", &self.full_name)
            .finish_non_exhaustive()
    }
}

#[expect(clippy::struct_excessive_bools)]
struct FaceMetadata {
    family_name: String,
    style_name: String,
    full_name: String,
    ps_name: String,
    weight_class: u16,
    width_class: u16,
    is_bold: bool,
    is_italic: bool,
    is_fixed_pitch: bool,
    is_serif: bool,
    is_sans: bool,
}

fn read_be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([*slice.first()?, *slice.get(1)?]))
}

fn read_be_i16(bytes: &[u8], offset: usize) -> Option<i16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(i16::from_be_bytes([*slice.first()?, *slice.get(1)?]))
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([
        *slice.first()?,
        *slice.get(1)?,
        *slice.get(2)?,
        *slice.get(3)?,
    ]))
}

fn best_localized_string(font: &FontRef<'_>, id: StringId) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for localized in font.localized_strings() {
        if localized.id() != id {
            continue;
        }
        let text = localized.to_string();
        let trimmed = text.trim_matches('\0').trim();
        if trimmed.is_empty() {
            continue;
        }
        let lang = localized.language();
        let priority = if lang == "en" {
            4
        } else if lang.starts_with("en") {
            3
        } else if localized.is_unicode() {
            2
        } else {
            1
        };
        if best.as_ref().is_none_or(|(p, _)| priority > *p) {
            best = Some((priority, trimmed.to_string()));
        }
    }
    best.map(|(_, s)| s)
}

#[expect(clippy::too_many_lines)]
fn extract_face_metadata(font: &FontRef<'_>) -> FaceMetadata {
    let family_name = best_localized_string(font, StringId::Family)
        .or_else(|| best_localized_string(font, StringId::TypographicFamily))
        .unwrap_or_default();
    let style_name = best_localized_string(font, StringId::SubFamily)
        .or_else(|| best_localized_string(font, StringId::TypographicSubFamily))
        .unwrap_or_else(|| "Regular".to_string());
    let full_name = best_localized_string(font, StringId::Full).unwrap_or_else(|| {
        if style_name.eq_ignore_ascii_case("regular") || style_name.is_empty() {
            family_name.clone()
        } else {
            format!("{family_name} {style_name}")
        }
    });
    let ps_name = best_localized_string(font, StringId::PostScript).unwrap_or_default();

    let mut weight_class = 400u16;
    let mut width_class = 5u16;
    let mut is_bold = false;
    let mut is_italic = false;
    let mut is_serif = false;
    let mut is_sans = false;
    let mut is_fixed_pitch = false;

    if let Some(os2) = font.table_by_tag(tag_from_bytes(b"OS/2")) {
        if let Some(w) = read_be_u16(os2, 4)
            && (1..=1000).contains(&w)
        {
            weight_class = w;
        }
        if let Some(wd) = read_be_u16(os2, 6)
            && (1..=9).contains(&wd)
        {
            width_class = wd;
        }
        // PANOSE bytes at offset 32..42: byte 0 = bFamilyType (2 = Latin Text),
        // byte 1 = bSerifStyle (2..=10 = Serif, 11..=15 = Sans), byte 3 = bProportion (9 = Monospace).
        if let Some(panose) = os2.get(32..42) {
            let fam_type = panose.first().copied().unwrap_or(0);
            let serif_style = panose.get(1).copied().unwrap_or(0);
            let proportion = panose.get(3).copied().unwrap_or(0);
            if fam_type == 2 {
                if (2..=10).contains(&serif_style) {
                    is_serif = true;
                } else if (11..=15).contains(&serif_style) {
                    is_sans = true;
                }
            }
            if proportion == 9 {
                is_fixed_pitch = true;
            }
        }
        if let Some(fs_selection) = read_be_u16(os2, 62) {
            if (fs_selection & 0x0020) != 0 {
                is_bold = true;
            }
            if (fs_selection & 0x0001) != 0 || (fs_selection & 0x0200) != 0 {
                is_italic = true;
            }
        }
    }

    if let Some(head) = font.table_by_tag(tag_from_bytes(b"head"))
        && let Some(mac_style) = read_be_u16(head, 44)
    {
        if (mac_style & 0x0001) != 0 {
            is_bold = true;
        }
        if (mac_style & 0x0002) != 0 {
            is_italic = true;
        }
    }

    if let Some(post) = font.table_by_tag(tag_from_bytes(b"post"))
        && let Some(fixed) = read_be_u32(post, 12)
        && fixed != 0
    {
        is_fixed_pitch = true;
    }

    if weight_class >= 600 {
        is_bold = true;
    }

    let style_lower = style_name.to_ascii_lowercase();
    if style_lower.contains("bold") {
        is_bold = true;
    }
    if style_lower.contains("italic") || style_lower.contains("oblique") {
        is_italic = true;
    }

    let family_lower = family_name.to_ascii_lowercase();
    if family_lower.contains("mono")
        || family_lower.contains("courier")
        || family_lower.contains("menlo")
        || family_lower.contains("consolas")
    {
        is_fixed_pitch = true;
    }
    if family_lower.contains("sans")
        || family_lower.contains("helvetica")
        || family_lower.contains("arial")
    {
        is_sans = true;
    } else if family_lower.contains("serif")
        || family_lower.contains("times")
        || family_lower.contains("georgia")
    {
        is_serif = true;
    }

    FaceMetadata {
        family_name,
        style_name,
        full_name,
        ps_name,
        weight_class,
        width_class,
        is_bold,
        is_italic,
        is_fixed_pitch,
        is_serif,
        is_sans,
    }
}

impl FontFace {
    /// Parses a `FontFace` from shared SFNT / TTC bytes and face index.
    #[must_use]
    pub(crate) fn from_bytes(data: Arc<[u8]>, face_index: u32) -> Option<Self> {
        let index = usize::try_from(face_index).ok()?;
        let font_ref = FontRef::from_index(&data, index)?;
        let metrics = font_ref.metrics(&[]);
        let units_per_em = if metrics.units_per_em == 0 {
            2048
        } else {
            metrics.units_per_em
        };
        let num_glyphs = metrics.glyph_count.max(1);

        // Extract ascent / descent / leading matching FreeType / OpenJDK behavior:
        // prefer OS/2 typo metrics when USE_TYPO_METRICS (bit 7 of fsSelection) is set,
        // else fall back to hhea table, else swash metrics.
        let mut ascent = metrics.ascent.abs();
        let mut descent = metrics.descent.abs();
        let mut leading = metrics.leading.max(0.0);
        let mut max_advance = metrics.max_width.max(f32::from(units_per_em) * 0.5);

        if let Some(os2) = font_ref.table_by_tag(tag_from_bytes(b"OS/2"))
            && let Some(fs_selection) = read_be_u16(os2, 62)
            && (fs_selection & 0x0080) != 0
            && let (Some(ta), Some(td), Some(tl)) = (
                read_be_i16(os2, 68),
                read_be_i16(os2, 70),
                read_be_i16(os2, 72),
            )
            && (ta != 0 || td != 0)
        {
            ascent = f32::from(ta).abs();
            descent = f32::from(td).abs();
            leading = f32::from(tl).max(0.0);
        } else if let Some(hhea) = font_ref.table_by_tag(tag_from_bytes(b"hhea"))
            && let (Some(ha), Some(hd), Some(hl)) = (
                read_be_i16(hhea, 4),
                read_be_i16(hhea, 6),
                read_be_i16(hhea, 8),
            )
        {
            if ha != 0 || hd != 0 {
                ascent = f32::from(ha).abs();
                descent = f32::from(hd).abs();
                leading = f32::from(hl).max(0.0);
            }
            if let Some(adv_max) = read_be_u16(hhea, 10)
                && adv_max > 0
            {
                max_advance = f32::from(adv_max);
            }
        }

        let meta = extract_face_metadata(&font_ref);
        Some(Self {
            data,
            face_index,
            units_per_em,
            num_glyphs,
            weight_class: meta.weight_class,
            width_class: meta.width_class,
            is_bold: meta.is_bold,
            is_italic: meta.is_italic,
            is_fixed_pitch: meta.is_fixed_pitch || metrics.is_monospace,
            ascent_units: ascent,
            descent_units: descent,
            leading_units: leading,
            max_advance_units: max_advance,
            family_name: meta.family_name,
            style_name: meta.style_name,
            full_name: meta.full_name,
            ps_name: meta.ps_name,
        })
    }

    /// Reconstructs a zero-copy `swash::FontRef` for this face.
    #[must_use]
    pub(crate) fn as_font_ref(&self) -> Option<FontRef<'_>> {
        let index = usize::try_from(self.face_index).ok()?;
        FontRef::from_index(&self.data, index)
    }

    /// Maps a Unicode scalar value to a glyph ID (`0` = `.notdef`).
    #[must_use]
    pub(crate) fn map_char(&self, codepoint: u32) -> u16 {
        let Some(font_ref) = self.as_font_ref() else {
            return 0;
        };
        font_ref.charmap().map(codepoint)
    }

    /// Returns raw bytes of an SFNT table identified by big-endian 32-bit `tag`.
    #[must_use]
    pub(crate) fn table_bytes(&self, tag: i32) -> Option<Vec<u8>> {
        let font_ref = self.as_font_ref()?;
        let raw_tag: Tag = tag.cast_unsigned();
        font_ref.table_by_tag(raw_tag).map(<[u8]>::to_vec)
    }
}

/// Metrics returned for `sun.font.StrikeMetrics`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StrikeMetricsData {
    pub ascent_x: f32,
    pub ascent_y: f32,
    pub descent_x: f32,
    pub descent_y: f32,
    pub baseline_x: f32,
    pub baseline_y: f32,
    pub leading_x: f32,
    pub leading_y: f32,
    pub max_advance_x: f32,
    pub max_advance_y: f32,
}

/// Rasterized glyph ready to be written into `StrikeCache` off-heap `GlyphInfo` memory.
#[derive(Clone, Debug)]
pub(crate) struct RasterizedGlyph {
    pub advance_x: f32,
    pub advance_y: f32,
    pub width: u16,
    pub height: u16,
    pub row_bytes: u16,
    pub top_left_x: f32,
    pub top_left_y: f32,
    pub pixels: Vec<u8>,
}

/// Positioned glyph emitted by `shape_run`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapedGlyph {
    pub glyph_id: u16,
    pub cluster_utf16: usize,
    pub x_offset: f32,
    pub y_offset: f32,
    pub x_advance: f32,
    pub y_advance: f32,
}

/// Per-strike scaler context holding transform, AA/FM hints, and synthetic style factors.
#[derive(Clone, Debug)]
pub(crate) struct ScalerContext {
    pub face: Arc<FontFace>,
    /// 2x2 device-space glyph transform `[m00, m10, m01, m11]` (`Java2D` Y-down).
    pub glyph_tx: [f64; 4],
    /// Inverse device transform `[m00, m10, m01, m11]` (identity for `FreetypeFontScaler`).
    pub inv_dev_tx: [f64; 4],
    pub aa_hint: i32,
    pub fm_hint: i32,
    pub boldness: f32,
    pub italic: f32,
}

/// Multiplies two 2x2 matrices `a * b` stored in `AffineTransform` column order
/// `[m00, m10, m01, m11]`.
#[must_use]
pub(crate) fn multiply_2x2(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[2].mul_add(b[1], a[0] * b[0]),
        a[3].mul_add(b[1], a[1] * b[0]),
        a[2].mul_add(b[3], a[0] * b[2]),
        a[3].mul_add(b[3], a[1] * b[2]),
    ]
}

impl ScalerContext {
    /// Returns the effective point/pixel scale height derived from `glyph_tx`.
    #[must_use]
    pub(crate) fn point_size(&self) -> f64 {
        let sy = self.glyph_tx[2].hypot(self.glyph_tx[3]);
        if sy > 1e-6 {
            sy
        } else {
            self.glyph_tx[0].hypot(self.glyph_tx[1]).max(1.0)
        }
    }

    /// Returns user-space transform `inv_dev_tx * glyph_tx` (used by `CStrike.getNativeGlyphAdvance`).
    #[must_use]
    pub(crate) fn user_tx(&self) -> [f64; 4] {
        multiply_2x2(self.inv_dev_tx, self.glyph_tx)
    }

    /// Returns `glyph_tx` concatenated with synthetic italic shear when `self.italic != 0.0`.
    #[must_use]
    fn effective_glyph_tx(&self) -> [f64; 4] {
        if self.italic.abs() > 1e-6 {
            let shear = -f64::from(self.italic) * 0.3;
            multiply_2x2(self.glyph_tx, [1.0, 0.0, shear, 1.0])
        } else {
            self.glyph_tx
        }
    }

    /// Returns true when `tx` is upright (no rotation/skew).
    #[must_use]
    fn is_upright(tx: [f64; 4]) -> bool {
        tx[1].abs() < 1e-5 && tx[2].abs() < 1e-5
    }

    /// Returns the normalized Y-up `zeno::Transform` to apply after `swash` scales by `point_size()`.
    #[must_use]
    fn normalized_zeno_transform(&self, pt_size: f64) -> Option<Transform> {
        let eff = self.effective_glyph_tx();
        let inv_pt = 1.0 / pt_size.max(1e-6);
        #[expect(clippy::cast_possible_truncation)]
        let xx = (eff[0] * inv_pt) as f32;
        #[expect(clippy::cast_possible_truncation)]
        let xy = (-eff[1] * inv_pt) as f32;
        #[expect(clippy::cast_possible_truncation)]
        let yx = (-eff[2] * inv_pt) as f32;
        #[expect(clippy::cast_possible_truncation)]
        let yy = (eff[3] * inv_pt) as f32;
        if (xx - 1.0).abs() < 1e-4 && xy.abs() < 1e-4 && yx.abs() < 1e-4 && (yy - 1.0).abs() < 1e-4
        {
            None
        } else {
            Some(Transform::new(xx, xy, yx, yy, 0.0, 0.0))
        }
    }

    /// Computes embolden strength in pixels when synthetic bold is enabled.
    #[must_use]
    fn embolden_strength(&self, pt_size: f64) -> f32 {
        if self.boldness > 1.01 {
            #[expect(clippy::cast_possible_truncation)]
            let s = ((f64::from(self.boldness) - 1.0) * pt_size * 0.05) as f32;
            s.clamp(0.35, 4.0)
        } else {
            0.0
        }
    }

    /// Resolves a `CStrike` glyph code (where negative values encode `-codepoint`).
    #[must_use]
    pub(crate) fn resolve_glyph_id(&self, glyph_code: i32) -> Option<u16> {
        if glyph_code >= INVISIBLE_GLYPH_THRESHOLD {
            return None;
        }
        if glyph_code < 0 {
            let cp = glyph_code.unsigned_abs();
            Some(self.face.map_char(cp))
        } else {
            u16::try_from(glyph_code).ok()
        }
    }

    /// Computes strike font metrics. When `unit_em_only` is `true` (for `CStrike.getFontMetrics`),
    /// returns 1.0-EM normalized metrics because `CStrike.java` multiplies by `glyphTx` and `invDevTx`.
    #[must_use]
    pub(crate) fn compute_strike_metrics(&self, unit_em_only: bool) -> StrikeMetricsData {
        let upem = f64::from(self.face.units_per_em).max(1.0);
        let a = f64::from(self.face.ascent_units) / upem;
        let d = f64::from(self.face.descent_units) / upem;
        let l = f64::from(self.face.leading_units) / upem;
        let m = f64::from(self.face.max_advance_units) / upem;

        if unit_em_only {
            #[expect(clippy::cast_possible_truncation)]
            return StrikeMetricsData {
                ascent_x: 0.0,
                ascent_y: -a as f32,
                descent_x: 0.0,
                descent_y: d as f32,
                baseline_x: 0.0,
                baseline_y: 0.0,
                leading_x: 0.0,
                leading_y: l as f32,
                max_advance_x: m as f32,
                max_advance_y: 0.0,
            };
        }

        let tx = self.glyph_tx;
        let xform = |vx: f64, vy: f64| -> (f64, f64) {
            (tx[2].mul_add(vy, tx[0] * vx), tx[3].mul_add(vy, tx[1] * vx))
        };
        let (mut ax, mut ay) = xform(0.0, -a);
        let (mut dx, mut dy) = xform(0.0, d);
        let (mut lx, mut ly) = xform(0.0, l);
        let (mut mx, mut my) = xform(m, 0.0);

        if self.fm_hint == FM_OFF && Self::is_upright(tx) {
            ax = ax.round();
            ay = ay.round();
            dx = dx.round();
            dy = dy.round();
            lx = lx.round();
            ly = ly.round();
            mx = mx.round();
            my = my.round();
        }

        #[expect(clippy::cast_possible_truncation)]
        StrikeMetricsData {
            ascent_x: ax as f32,
            ascent_y: ay as f32,
            descent_x: dx as f32,
            descent_y: dy as f32,
            baseline_x: 0.0,
            baseline_y: 0.0,
            leading_x: lx as f32,
            leading_y: ly as f32,
            max_advance_x: mx as f32,
            max_advance_y: my as f32,
        }
    }

    /// Computes horizontal & vertical advance `(adv_x, adv_y)` for `glyph_id`.
    #[must_use]
    pub(crate) fn glyph_advance(&self, glyph_id: u16, use_user_tx: bool) -> (f32, f32) {
        let Some(font_ref) = self.face.as_font_ref() else {
            return (0.0, 0.0);
        };
        let upem = f64::from(self.face.units_per_em).max(1.0);
        let raw_adv = f64::from(font_ref.glyph_metrics(&[]).advance_width(glyph_id));
        let adv_em = raw_adv / upem;
        let tx = if use_user_tx {
            self.user_tx()
        } else {
            self.glyph_tx
        };
        let mut ax = tx[0] * adv_em;
        let mut ay = tx[1] * adv_em;
        if self.boldness > 1.01 && raw_adv > 0.0 {
            let bump = f64::from(self.embolden_strength(self.point_size()));
            let scale_len = tx[0].hypot(tx[1]);
            if scale_len > 1e-6 {
                ax = f64::mul_add(bump, tx[0] / scale_len, ax);
                ay = f64::mul_add(bump, tx[1] / scale_len, ay);
            }
        }
        if self.fm_hint == FM_OFF && Self::is_upright(tx) {
            ax = ax.round();
            ay = ay.round();
        }
        #[expect(clippy::cast_possible_truncation)]
        (ax as f32, ay as f32)
    }

    /// Extracts a transformed `Java2D` Y-down vector outline for `glyph_id` translated by
    /// `(offset_x, offset_y)`.
    #[must_use]
    pub(crate) fn glyph_outline(
        &self,
        glyph_id: u16,
        offset_x: f32,
        offset_y: f32,
    ) -> (Vec<i8>, Vec<f32>) {
        let Some(font_ref) = self.face.as_font_ref() else {
            return (Vec::new(), Vec::new());
        };
        let pt_size = self.point_size();
        let mut scale_ctx = ScaleContext::new();
        #[expect(clippy::cast_possible_truncation)]
        let mut scaler = scale_ctx
            .builder(font_ref)
            .size(pt_size as f32)
            .hint(false)
            .build();
        let Some(mut outline) = scaler.scale_outline(glyph_id) else {
            return (Vec::new(), Vec::new());
        };
        let embolden = self.embolden_strength(pt_size);
        if embolden > 0.0 {
            outline.embolden(embolden, embolden);
        }
        if let Some(tx) = self.normalized_zeno_transform(pt_size) {
            outline.transform(&tx);
        }

        let mut types = Vec::new();
        let mut coords = Vec::new();
        for cmd in outline.path().commands() {
            match cmd {
                Command::MoveTo(p) => {
                    types.push(SEG_MOVETO);
                    coords.push(p.x + offset_x);
                    coords.push(-p.y + offset_y);
                }
                Command::LineTo(p) => {
                    types.push(SEG_LINETO);
                    coords.push(p.x + offset_x);
                    coords.push(-p.y + offset_y);
                }
                Command::QuadTo(c, p) => {
                    types.push(SEG_QUADTO);
                    coords.push(c.x + offset_x);
                    coords.push(-c.y + offset_y);
                    coords.push(p.x + offset_x);
                    coords.push(-p.y + offset_y);
                }
                Command::CurveTo(c1, c2, p) => {
                    types.push(SEG_CUBICTO);
                    coords.push(c1.x + offset_x);
                    coords.push(-c1.y + offset_y);
                    coords.push(c2.x + offset_x);
                    coords.push(-c2.y + offset_y);
                    coords.push(p.x + offset_x);
                    coords.push(-p.y + offset_y);
                }
                Command::Close => {
                    types.push(SEG_CLOSE);
                }
            }
        }
        (types, coords)
    }

    /// Returns the `Java2D` Y-down bounding box `[x, y, width, height]` of `glyph_id`'s outline.
    #[must_use]
    pub(crate) fn glyph_outline_bounds(&self, glyph_id: u16) -> [f32; 4] {
        let Some(font_ref) = self.face.as_font_ref() else {
            return [0.0; 4];
        };
        let pt_size = self.point_size();
        let mut scale_ctx = ScaleContext::new();
        #[expect(clippy::cast_possible_truncation)]
        let mut scaler = scale_ctx
            .builder(font_ref)
            .size(pt_size as f32)
            .hint(false)
            .build();
        let Some(mut outline) = scaler.scale_outline(glyph_id) else {
            return [0.0; 4];
        };
        let embolden = self.embolden_strength(pt_size);
        if embolden > 0.0 {
            outline.embolden(embolden, embolden);
        }
        if let Some(tx) = self.normalized_zeno_transform(pt_size) {
            outline.transform(&tx);
        }
        if outline.points().is_empty() {
            return [0.0; 4];
        }
        let bounds = outline.bounds();
        let w = (bounds.max.x - bounds.min.x).max(0.0);
        let h = (bounds.max.y - bounds.min.y).max(0.0);
        // Convert Y-up bounds [min.y..max.y] to Java2D Y-down [-max.y..-min.y]
        [bounds.min.x, -bounds.max.y, w, h]
    }

    /// Returns a specific scaled outline control point for `GPOS` anchor attachment.
    #[must_use]
    pub(crate) fn glyph_contour_point(
        &self,
        glyph_id: u16,
        pt_number: usize,
    ) -> Option<(f32, f32)> {
        let font_ref = self.face.as_font_ref()?;
        let pt_size = self.point_size();
        let mut scale_ctx = ScaleContext::new();
        #[expect(clippy::cast_possible_truncation)]
        let mut scaler = scale_ctx
            .builder(font_ref)
            .size(pt_size as f32)
            .hint(false)
            .build();
        let mut outline = scaler.scale_outline(glyph_id)?;
        let embolden = self.embolden_strength(pt_size);
        if embolden > 0.0 {
            outline.embolden(embolden, embolden);
        }
        if let Some(tx) = self.normalized_zeno_transform(pt_size) {
            outline.transform(&tx);
        }
        let pt = outline.points().get(pt_number)?;
        Some((pt.x, -pt.y))
    }

    /// Rasterizes `glyph_id` into a `RasterizedGlyph` suitable for `StrikeCache` off-heap storage.
    #[expect(clippy::too_many_lines)]
    #[must_use]
    pub(crate) fn rasterize_glyph(
        &self,
        glyph_id: u16,
        subpixel_offset: (f32, f32),
    ) -> RasterizedGlyph {
        let (advance_x, advance_y) = self.glyph_advance(glyph_id, false);
        let empty = RasterizedGlyph {
            advance_x,
            advance_y,
            width: 0,
            height: 0,
            row_bytes: 0,
            top_left_x: 0.0,
            top_left_y: 0.0,
            pixels: Vec::new(),
        };
        let Some(font_ref) = self.face.as_font_ref() else {
            return empty;
        };
        let pt_size = self.point_size();
        if !pt_size.is_finite() || pt_size <= 0.0 {
            return empty;
        }
        let is_lcd = matches!(
            self.aa_hint,
            AA_LCD_HRGB | AA_LCD_HBGR | AA_LCD_VRGB | AA_LCD_VBGR
        );
        let is_bgr = matches!(self.aa_hint, AA_LCD_HBGR | AA_LCD_VBGR);
        let format = if is_lcd {
            if is_bgr {
                Format::subpixel_bgra()
            } else {
                Format::Subpixel
            }
        } else {
            Format::Alpha
        };

        let mut scale_ctx = ScaleContext::new();
        let hint = self.aa_hint == AA_OFF && Self::is_upright(self.glyph_tx);
        #[expect(clippy::cast_possible_truncation)]
        let mut scaler = scale_ctx
            .builder(font_ref)
            .size(pt_size as f32)
            .hint(hint)
            .build();
        let sources = [
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
            Source::Bitmap(StrikeWith::BestFit),
        ];
        let mut renderer = Render::new(&sources);
        renderer.format(format);
        renderer.offset(Vector::new(subpixel_offset.0, -subpixel_offset.1));
        let embolden = self.embolden_strength(pt_size);
        if embolden > 0.0 {
            renderer.embolden(embolden);
        }
        if let Some(tx) = self.normalized_zeno_transform(pt_size) {
            renderer.transform(Some(tx));
        }
        let Some(image) = renderer.render(&mut scaler, glyph_id) else {
            return empty;
        };
        let img_width = image.placement.width;
        let img_height = image.placement.height;
        if img_width == 0 || img_height == 0 || image.data.is_empty() {
            return empty;
        }
        let (Ok(width), Ok(height)) = (u16::try_from(img_width), u16::try_from(img_height)) else {
            return empty;
        };

        let (row_bytes, pixels) = match image.content {
            Content::Color => {
                // Convert straight RGBA bytes to premultiplied IntArgbPre (native-endian u32).
                let Some(rb) = width.checked_mul(4) else {
                    return empty;
                };
                let mut out = Vec::with_capacity(usize::from(rb) * usize::from(height));
                for chunk in image.data.as_chunks::<4>().0 {
                    let r = u32::from(chunk.first().copied().unwrap_or(0));
                    let g = u32::from(chunk.get(1).copied().unwrap_or(0));
                    let b = u32::from(chunk.get(2).copied().unwrap_or(0));
                    let a = u32::from(chunk.get(3).copied().unwrap_or(0));
                    let pr = (r * a + 127) / 255;
                    let pg = (g * a + 127) / 255;
                    let pb = (b * a + 127) / 255;
                    let argb_pre = (a << 24) | (pr << 16) | (pg << 8) | pb;
                    out.extend_from_slice(&argb_pre.to_ne_bytes());
                }
                (rb, out)
            }
            Content::SubpixelMask => {
                // Convert 4-byte RGBA subpixel mask into OpenJDK's 3-byte RGB (or BGR) LCD mask.
                let Some(rb) = width.checked_mul(3) else {
                    return empty;
                };
                let mut out = Vec::with_capacity(usize::from(rb) * usize::from(height));
                for chunk in image.data.as_chunks::<4>().0 {
                    let c0 = chunk.first().copied().unwrap_or(0);
                    let c1 = chunk.get(1).copied().unwrap_or(0);
                    let c2 = chunk.get(2).copied().unwrap_or(0);
                    if is_bgr {
                        out.push(c2);
                        out.push(c1);
                        out.push(c0);
                    } else {
                        out.push(c0);
                        out.push(c1);
                        out.push(c2);
                    }
                }
                (rb, out)
            }
            Content::Mask => {
                let mut out = image.data;
                if self.aa_hint == AA_OFF {
                    for px in &mut out {
                        *px = if *px >= 128 { 255 } else { 0 };
                    }
                }
                (width, out)
            }
        };

        #[expect(clippy::cast_precision_loss)]
        let top_left_x = image.placement.left as f32;
        #[expect(clippy::cast_precision_loss)]
        let top_left_y = -(image.placement.top as f32);

        RasterizedGlyph {
            advance_x,
            advance_y,
            width,
            height,
            row_bytes,
            top_left_x,
            top_left_y,
            pixels,
        }
    }
}

/// Maps `sun.font.Script` integer constants to `swash::text::Script`.
#[must_use]
pub(crate) fn java_script_to_swash(script: i32) -> Script {
    match script {
        1 => Script::Inherited,
        2 => Script::Arabic,
        3 => Script::Armenian,
        4 => Script::Bengali,
        5 => Script::Bopomofo,
        6 => Script::Cherokee,
        7 => Script::Coptic,
        8 => Script::Cyrillic,
        9 => Script::Deseret,
        10 => Script::Devanagari,
        11 => Script::Ethiopic,
        12 => Script::Georgian,
        13 => Script::Gothic,
        14 => Script::Greek,
        15 => Script::Gujarati,
        16 => Script::Gurmukhi,
        17 => Script::Han,
        18 => Script::Hangul,
        19 => Script::Hebrew,
        20 => Script::Hiragana,
        21 => Script::Kannada,
        22 => Script::Katakana,
        23 => Script::Khmer,
        24 => Script::Lao,
        25 => Script::Latin,
        26 => Script::Malayalam,
        27 => Script::Mongolian,
        28 => Script::Myanmar,
        29 => Script::Ogham,
        30 => Script::OldItalic,
        31 => Script::Oriya,
        32 => Script::Runic,
        33 => Script::Sinhala,
        34 => Script::Syriac,
        35 => Script::Tamil,
        36 => Script::Telugu,
        37 => Script::Thaana,
        38 => Script::Thai,
        39 => Script::Tibetan,
        40 => Script::CanadianAboriginal,
        41 => Script::Yi,
        42 => Script::Tagalog,
        43 => Script::Hanunoo,
        44 => Script::Buhid,
        45 => Script::Tagbanwa,
        _ => Script::Common,
    }
}

/// Decodes a UTF-16 slice `[offset..limit]` into `(char, utf16_index, utf16_len)` tuples.
fn decode_utf16_tokens(text: &[u16], offset: usize, limit: usize) -> Vec<Token> {
    let end = limit.min(text.len());
    let start = offset.min(end);
    let mut tokens = Vec::with_capacity(end.saturating_sub(start));
    let mut i = start;
    while i < end {
        let code = text.get(i).copied().unwrap_or(0);
        let (ch, len) = if (0xD800..=0xDBFF).contains(&code)
            && i + 1 < end
            && let Some(&low) = text.get(i + 1)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            let cp = 0x1_0000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
            (char::from_u32(cp).unwrap_or('\u{FFFD}'), 2u8)
        } else {
            (char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'), 1u8)
        };
        tokens.push(Token {
            ch,
            offset: u32::try_from(i).unwrap_or(u32::MAX),
            len,
            info: ch.properties().into(),
            data: 0,
        });
        i += usize::from(len);
    }
    tokens
}

/// Shapes a UTF-16 text run with `OpenType` GSUB/GPOS and AAT `morx`/`kerx` via `swash`.
#[must_use]
#[expect(clippy::too_many_arguments)]
pub(crate) fn shape_run(
    face: &FontFace,
    text: &[u16],
    offset: usize,
    limit: usize,
    script_id: i32,
    pt_size: f32,
    matrix: [f32; 4],
    flags: i32,
) -> Vec<ShapedGlyph> {
    let Some(font_ref) = face.as_font_ref() else {
        return Vec::new();
    };
    let tokens = decode_utf16_tokens(text, offset, limit);
    if tokens.is_empty() {
        return Vec::new();
    }

    let script = java_script_to_swash(script_id);
    let direction = if flags < 0 {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    };
    let enable_kern = (flags & 1) != 0;
    let enable_liga = (flags & 2) != 0;

    // Matrix is [m00, m10, m01, m11] (Java2D Y-down).
    // Shape at `size = pt_size`, then transform by normalized `matrix / pt_size`.
    let safe_pt = if pt_size.is_finite() && pt_size > 1e-4 {
        pt_size
    } else {
        matrix[2]
            .hypot(matrix[3])
            .max(matrix[0].hypot(matrix[1]))
            .max(1.0)
    };
    let inv_pt = 1.0 / safe_pt;
    let n00 = matrix[0] * inv_pt;
    let n10 = matrix[1] * inv_pt;
    let n01 = matrix[2] * inv_pt;
    let n11 = matrix[3] * inv_pt;

    let mut features = Vec::with_capacity(3);
    features.push(("kern", u16::from(enable_kern)));
    if !enable_liga
        && matches!(
            script,
            Script::Latin | Script::Common | Script::Greek | Script::Cyrillic
        )
    {
        features.push(("liga", 0u16));
        features.push(("clig", 0u16));
    } else if enable_liga {
        features.push(("liga", 1u16));
        features.push(("clig", 1u16));
    }

    let mut shape_ctx = ShapeContext::new();
    let mut shaper = shape_ctx
        .builder(font_ref)
        .script(script)
        .direction(direction)
        .size(safe_pt)
        .features(features)
        .build();

    let mut parser = Parser::new(script, tokens.into_iter());
    let mut cluster = CharCluster::new();
    while parser.next(&mut cluster) {
        shaper.add_cluster(&cluster);
    }

    let mut out = Vec::new();
    shaper.shape_with(|glyph_cluster| {
        let cluster_idx = usize::try_from(glyph_cluster.source.start).unwrap_or(offset);
        for g in glyph_cluster.glyphs {
            // Convert swash Y-up offsets (g.x, g.y) to Java2D Y-down (g.x, -g.y) and apply
            // normalized transform matrix.
            let jx = g.x;
            let jy = -g.y;
            let x_offset = n01.mul_add(jy, n00 * jx);
            let y_offset = n11.mul_add(jy, n10 * jx);
            let x_advance = n00 * g.advance;
            let y_advance = n10 * g.advance;
            out.push(ShapedGlyph {
                glyph_id: g.id,
                cluster_utf16: cluster_idx,
                x_offset,
                y_offset,
                x_advance,
                y_advance,
            });
        }
    });
    out
}

/// Per-VM state for all font faces, scaler contexts, color glyph surfaces, and OS font discovery.
pub(crate) struct FontEngine {
    next_id: AtomicI64,
    faces: RwLock<AHashMap<i64, Arc<FontFace>>>,
    contexts: RwLock<AHashMap<i64, Arc<ScalerContext>>>,
    color_surfaces: RwLock<AHashMap<i64, i64>>,
    os_fonts: OnceLock<OsFontCatalog>,
    extra_fonts: RwLock<Vec<DiscoveredFace>>,
    file_cache: RwLock<AHashMap<PathBuf, Arc<[u8]>>>,
}

impl fmt::Debug for FontEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontEngine")
            .field("faces", &self.faces.read().len())
            .field("contexts", &self.contexts.read().len())
            .field("color_surfaces", &self.color_surfaces.read().len())
            .finish_non_exhaustive()
    }
}

impl Default for FontEngine {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(100),
            faces: RwLock::new(AHashMap::new()),
            contexts: RwLock::new(AHashMap::new()),
            color_surfaces: RwLock::new(AHashMap::new()),
            os_fonts: OnceLock::new(),
            extra_fonts: RwLock::new(Vec::new()),
            file_cache: RwLock::new(AHashMap::new()),
        }
    }
}

impl FontEngine {
    /// Returns the per-VM `FontEngine` instance.
    ///
    /// # Errors
    ///
    /// Returns an error if the VM resource manager fails to initialize the engine.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Allocates a new unique non-zero handle ID.
    #[must_use]
    pub(crate) fn next_handle(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Inserts a `FontFace` and returns its opaque handle.
    #[must_use]
    pub(crate) fn insert_face(&self, face: Arc<FontFace>) -> i64 {
        let id = self.next_handle();
        self.faces.write().insert(id, face);
        id
    }

    /// Looks up a `FontFace` by handle.
    #[must_use]
    pub(crate) fn get_face(&self, id: i64) -> Option<Arc<FontFace>> {
        if id == 0 {
            return None;
        }
        self.faces.read().get(&id).cloned()
    }

    /// Removes a `FontFace` handle.
    pub(crate) fn remove_face(&self, id: i64) {
        if id != 0 {
            self.faces.write().remove(&id);
        }
    }

    /// Inserts a `ScalerContext` and returns its opaque handle.
    #[must_use]
    pub(crate) fn insert_context(&self, ctx: Arc<ScalerContext>) -> i64 {
        let id = self.next_handle();
        self.contexts.write().insert(id, ctx);
        id
    }

    /// Looks up a `ScalerContext` by handle.
    #[must_use]
    pub(crate) fn get_context(&self, id: i64) -> Option<Arc<ScalerContext>> {
        if id == 0 || id == NULL_SCALER_CONTEXT_HANDLE {
            return None;
        }
        self.contexts.read().get(&id).cloned()
    }

    /// Removes a `ScalerContext` handle (no-op for `0` or `NULL_SCALER_CONTEXT_HANDLE`).
    pub(crate) fn remove_context(&self, id: i64) {
        if id != 0 && id != NULL_SCALER_CONTEXT_HANDLE {
            self.contexts.write().remove(&id);
        }
    }

    /// Allocates a surface ID for `ColorGlyphSurfaceData`.
    #[must_use]
    pub(crate) fn create_color_surface(&self) -> i64 {
        let id = self.next_handle();
        self.color_surfaces.write().insert(id, 0);
        id
    }

    /// Sets the active `GlyphInfo*` pointer on a `ColorGlyphSurfaceData` surface.
    pub(crate) fn set_color_surface_glyph(&self, surface_id: i64, glyph_ptr: i64) {
        if surface_id != 0 {
            self.color_surfaces.write().insert(surface_id, glyph_ptr);
        }
    }

    /// Returns the active `GlyphInfo*` pointer on a `ColorGlyphSurfaceData` surface, if any.
    #[must_use]
    pub(crate) fn get_color_surface_glyph(&self, surface_id: i64) -> Option<i64> {
        if surface_id == 0 {
            return None;
        }
        self.color_surfaces.read().get(&surface_id).copied()
    }

    /// Returns the lazily scanned OS font catalog.
    #[must_use]
    pub(crate) fn os_catalog(&self, java_home: Option<&Path>) -> &OsFontCatalog {
        self.os_fonts.get_or_init(|| OsFontCatalog::scan(java_home))
    }

    /// Registers all faces from an additional font file path (dynamic / directory font loading).
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub(crate) fn register_extra_font_file(&self, path: &Path) -> Vec<DiscoveredFace> {
        let discovered = inspect_font_file(path);
        if !discovered.is_empty() {
            self.extra_fonts.write().extend(discovered.iter().cloned());
        }
        discovered
    }

    /// Removes all dynamically registered faces associated with `path`.
    pub(crate) fn unregister_extra_font_file(&self, path: &Path) {
        self.extra_fonts.write().retain(|face| face.path != path);
        self.file_cache.write().remove(path);
    }

    /// Loads and caches immutable file bytes for `path` so TTC faces share one allocation.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub(crate) fn load_file_bytes(&self, path: &Path) -> Option<Arc<[u8]>> {
        let cached = self.file_cache.read().get(path).cloned();
        if let Some(cached) = cached {
            return Some(cached);
        }
        let bytes = std::fs::read(path).ok()?;
        let arc: Arc<[u8]> = Arc::from(bytes);
        self.file_cache
            .write()
            .insert(path.to_path_buf(), arc.clone());
        Some(arc)
    }

    /// Resolves a font name + Java `Font` style bitmask (`1 = BOLD, 2 = ITALIC`) against
    /// dynamically registered fonts and the OS font catalog, loading a `FontFace`.
    #[cfg_attr(target_family = "wasm", expect(clippy::unused_self))]
    #[must_use]
    pub(crate) fn load_named_font(
        &self,
        name: &str,
        style: i32,
        java_home: Option<&Path>,
    ) -> Option<Arc<FontFace>> {
        #[cfg(target_family = "wasm")]
        {
            let _ = (name, style, java_home);
            None
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let extra = self.extra_fonts.read();
            let catalog = self.os_catalog(java_home);
            let want_bold = (style & 1) != 0;
            let want_italic = (style & 2) != 0;

            let best = extra
                .iter()
                .chain(catalog.faces.iter())
                .max_by_key(|face| score_named_match(face, name, want_bold, want_italic))
                .cloned()?;
            drop(extra);
            let data = self.load_file_bytes(&best.path)?;
            FontFace::from_bytes(data, best.face_index).map(Arc::new)
        }
    }

    /// Resolves an X11 XLFD string (e.g. `-*-helvetica-bold-o-normal-*-*-120-*-*-p-*-iso8859-1`)
    /// to a matching discovered `FontFace`.
    #[must_use]
    pub(crate) fn load_xlfd_font(
        &self,
        xlfd: &str,
        java_home: Option<&Path>,
    ) -> Option<Arc<FontFace>> {
        let (family, style) = parse_xlfd(xlfd);
        self.load_named_font(&family, style, java_home)
    }

    /// Returns true if an OS or registered font matches the XLFD family.
    #[must_use]
    pub(crate) fn xlfd_exists(&self, xlfd: &str, java_home: Option<&Path>) -> bool {
        let (family, _) = parse_xlfd(xlfd);
        let target = normalize_font_name(&family);
        let extra = self.extra_fonts.read();
        let catalog = self.os_catalog(java_home);
        if target.is_empty() || target == "*" {
            return !extra.is_empty() || !catalog.faces.is_empty();
        }
        extra.iter().chain(catalog.faces.iter()).any(|face| {
            let fam = normalize_font_name(&face.family_name);
            let full = normalize_font_name(&face.full_name);
            fam == target || full == target || fam.contains(&target)
        })
    }
}

fn normalize_font_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

#[cfg(not(target_family = "wasm"))]
fn score_named_match(
    face: &DiscoveredFace,
    query: &str,
    want_bold: bool,
    want_italic: bool,
) -> i32 {
    let q_lower = query.trim().to_ascii_lowercase();
    let q_norm = normalize_font_name(query);
    let full_lower = face.full_name.to_ascii_lowercase();
    let fam_lower = face.family_name.to_ascii_lowercase();
    let ps_lower = face.ps_name.to_ascii_lowercase();
    let full_norm = normalize_font_name(&face.full_name);
    let fam_norm = normalize_font_name(&face.family_name);
    let ps_norm = normalize_font_name(&face.ps_name);

    let mut score = 0i32;

    if full_lower == q_lower || ps_lower == q_lower {
        score += 1000;
    } else if full_norm == q_norm || ps_norm == q_norm {
        score += 900;
    } else if fam_lower == q_lower {
        score += 750;
    } else if fam_norm == q_norm {
        score += 700;
    } else if !q_norm.is_empty() && (full_norm.contains(&q_norm) || fam_norm.contains(&q_norm)) {
        score += 400;
    } else {
        // Logical fallback matching (SansSerif / Serif / Monospaced / Dialog / DialogInput)
        if q_lower.contains("mono")
            || q_lower.contains("courier")
            || q_lower.contains("menlo")
            || q_lower.contains("dialoginput")
        {
            if face.is_fixed_pitch {
                score += 250;
            }
        } else if q_lower.contains("serif") && !q_lower.contains("sans")
            || q_lower.contains("times")
        {
            if face.is_serif && !face.is_fixed_pitch {
                score += 250;
            }
        } else if face.is_sans && !face.is_fixed_pitch {
            score += 200;
        }
        // Prefer reliable Latin system fonts as fallback
        if fam_lower.contains("lucida grande")
            || fam_lower.contains("helvetica")
            || fam_lower.contains("dejavu")
            || fam_lower.contains("liberation")
            || fam_lower.contains("arial")
        {
            score += 80;
        }
    }

    // Avoid hidden macOS system faces unless explicitly requested with leading '.'
    if face.family_name.starts_with('.') && !query.starts_with('.') {
        score -= 300;
    }
    if face.is_bold == want_bold {
        score += 60;
    } else {
        score -= 30;
    }
    if face.is_italic == want_italic {
        score += 60;
    } else {
        score -= 30;
    }

    score
}

/// Parses an X11 XLFD name (`-foundry-family-weight-slant-...`) into `(family, style)`.
#[must_use]
pub(crate) fn parse_xlfd(xlfd: &str) -> (String, i32) {
    let parts: Vec<&str> = xlfd.split('-').collect();
    if parts.len() >= 5 {
        let family = parts.get(2).copied().unwrap_or("sans").trim();
        let weight = parts.get(3).copied().unwrap_or("").to_ascii_lowercase();
        let slant = parts.get(4).copied().unwrap_or("").to_ascii_lowercase();
        let mut style = 0i32;
        if weight.contains("bold") || weight.contains("demi") || weight.contains("black") {
            style |= 1;
        }
        if slant == "i" || slant == "o" || slant.contains("italic") || slant.contains("oblique") {
            style |= 2;
        }
        let family_name = if family.is_empty() || family == "*" {
            "SansSerif".to_string()
        } else {
            family.to_string()
        };
        (family_name, style)
    } else {
        (xlfd.trim().to_string(), 0)
    }
}

/// Extracts raw font bytes from a `sun.font.Font2D` / `sun.font.FileFont` Java object.
///
/// Fast path: reads `platName` from disk through `FontEngine::file_cache`.
/// Fallback (custom `FileFont` or `wasm32`): invokes `FileFont.readBlock(II)Ljava/nio/ByteBuffer;`.
///
/// # Errors
///
/// Returns an error if a Java callback fails unexpectedly.
pub(crate) async fn read_font_bytes_from_font2d<T: Thread + 'static>(
    thread: &Arc<T>,
    engine: &FontEngine,
    font: &Value,
    filesize_hint: i32,
) -> Result<Option<Arc<[u8]>>> {
    if font.is_null() {
        return Ok(None);
    }
    let plat_name = {
        let obj = font.as_object_ref()?;
        obj.value("platName")
            .ok()
            .and_then(|v| v.as_string().ok())
            .filter(|s| !s.is_empty())
    };

    #[cfg(not(target_family = "wasm"))]
    if let Some(path_str) = plat_name.as_deref() {
        let path = Path::new(path_str);
        if let Some(bytes) = engine.load_file_bytes(path) {
            return Ok(Some(bytes));
        }
    }

    let _ = (&engine, &plat_name);

    // Fallback: invoke FileFont.readBlock(int offset, int length) if present.
    let file_size = if filesize_hint > 0 {
        filesize_hint
    } else {
        let obj = font.as_object_ref()?;
        obj.value("fileSize")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0)
    };
    if file_size <= 0 {
        return Ok(None);
    }

    let class = font.as_object_ref()?.class().clone();
    let Ok(resolved) = class.resolve_method("readBlock", "(II)Ljava/nio/ByteBuffer;") else {
        return Ok(None);
    };
    let Ok(read_block) = class.select_concrete_method(&resolved) else {
        return Ok(None);
    };
    let total = usize::try_from(file_size).unwrap_or(0);
    let mut out = Vec::with_capacity(total);
    let mut offset = 0usize;
    let chunk_size = 65_536usize;
    while offset < total {
        let len = (total - offset).min(chunk_size);
        let Ok(off_i32) = i32::try_from(offset) else {
            break;
        };
        let Ok(len_i32) = i32::try_from(len) else {
            break;
        };
        let Some(bb) = thread
            .execute(
                &read_block.declaring_class,
                &read_block.method,
                &[font.clone(), Value::Int(off_i32), Value::Int(len_i32)],
            )
            .await?
        else {
            break;
        };
        if bb.is_null() {
            break;
        }
        let chunk_bytes = {
            let bb_obj = bb.as_object_ref()?;
            let hb = bb_obj.value("hb")?;
            let pos = usize::try_from(bb_obj.value("position")?.as_i32().unwrap_or(0)).unwrap_or(0);
            let lim = usize::try_from(bb_obj.value("limit")?.as_i32().unwrap_or(0)).unwrap_or(0);
            let off = usize::try_from(bb_obj.value("offset")?.as_i32().unwrap_or(0)).unwrap_or(0);
            let hb_vec = hb.as_byte_vec_ref()?;
            let start = off.saturating_add(pos).min(hb_vec.len());
            let end = off.saturating_add(lim).min(hb_vec.len());
            hb_vec
                .get(start..end)
                .map_or_default(|s| s.iter().map(|&b| b.cast_unsigned()).collect::<Vec<u8>>())
        };
        if chunk_bytes.is_empty() {
            break;
        }
        offset += chunk_bytes.len();
        out.extend_from_slice(&chunk_bytes);
    }

    if out.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Arc::from(out)))
    }
}

/// Resolves a `FontFace` from a `sun.font.Font2D` object and optional platform native font pointer.
///
/// # Errors
///
/// Returns an error if Java field access fails unexpectedly.
pub(crate) async fn resolve_font_face<T: Thread + 'static>(
    thread: &Arc<T>,
    engine: &FontEngine,
    font: &Value,
    platform_ptr: i64,
) -> Result<Option<Arc<FontFace>>> {
    if let Some(face) = engine.get_face(platform_ptr) {
        return Ok(Some(face));
    }
    if font.is_null() {
        return Ok(None);
    }
    // Check FileFont.scaler.nativeScaler or CFont.nativeFontPtr if present.
    let (scaler_ptr, native_ptr, font_index, family_name, style) = {
        let obj = font.as_object_ref()?;
        let scaler_ptr = obj
            .value("scaler")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| {
                let s = v.as_object_ref().ok()?;
                s.value("nativeScaler").ok()
            })
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let native_ptr = obj
            .value("nativeFontPtr")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        let font_index = obj
            .value("fontIndex")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let family_name = obj
            .value("fullName")
            .ok()
            .and_then(|v| v.as_string().ok())
            .or_else(|| {
                let v = obj.value("familyName").ok()?;
                v.as_string().ok()
            })
            .unwrap_or_default();
        let style = obj
            .value("style")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        (scaler_ptr, native_ptr, font_index, family_name, style)
    };

    if let Some(face) = engine.get_face(scaler_ptr) {
        return Ok(Some(face));
    }
    if let Some(face) = engine.get_face(native_ptr) {
        return Ok(Some(face));
    }
    if let Some(bytes) = read_font_bytes_from_font2d(thread, engine, font, 0).await? {
        let idx = u32::try_from(font_index.max(0)).unwrap_or(0);
        if let Some(face) = FontFace::from_bytes(bytes, idx) {
            return Ok(Some(Arc::new(face)));
        }
    }
    if !family_name.is_empty() {
        let vm = thread.vm()?;
        if let Some(face) = engine.load_named_font(&family_name, style, Some(vm.java_home())) {
            return Ok(Some(face));
        }
    }
    Ok(None)
}

/// Allocates and populates a `sun/font/StrikeMetrics` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_strike_metrics<T: Thread + 'static>(
    thread: &Arc<T>,
    metrics: &StrikeMetricsData,
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("sun/font/StrikeMetrics").await?;
    let mut object = Object::new(class)?;
    object.set_value("ascentX", Value::Float(metrics.ascent_x))?;
    object.set_value("ascentY", Value::Float(metrics.ascent_y))?;
    object.set_value("descentX", Value::Float(metrics.descent_x))?;
    object.set_value("descentY", Value::Float(metrics.descent_y))?;
    object.set_value("baselineX", Value::Float(metrics.baseline_x))?;
    object.set_value("baselineY", Value::Float(metrics.baseline_y))?;
    object.set_value("leadingX", Value::Float(metrics.leading_x))?;
    object.set_value("leadingY", Value::Float(metrics.leading_y))?;
    object.set_value("maxAdvanceX", Value::Float(metrics.max_advance_x))?;
    object.set_value("maxAdvanceY", Value::Float(metrics.max_advance_y))?;
    Ok(Value::new_object(
        vm.garbage_collector(),
        Reference::Object(object),
    ))
}

/// Allocates and populates a `java/awt/geom/GeneralPath` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_general_path<T: Thread + 'static>(
    thread: &Arc<T>,
    point_types: Vec<i8>,
    float_coords: Vec<f32>,
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("java/awt/geom/GeneralPath").await?;
    let mut object = Object::new(class)?;
    let num_types = i32::try_from(point_types.len()).unwrap_or(0);
    let num_coords = i32::try_from(float_coords.len()).unwrap_or(0);
    // Ensure non-empty backing arrays matching GeneralPath() invariants so append/path ops never NPE.
    let types_vec = if point_types.is_empty() {
        vec![0i8; 20]
    } else {
        point_types
    };
    let coords_vec = if float_coords.is_empty() {
        vec![0.0f32; 40]
    } else {
        float_coords
    };
    let types_val = Value::new_object(vm.garbage_collector(), Reference::from(types_vec));
    let coords_val = Value::new_object(vm.garbage_collector(), Reference::from(coords_vec));
    object.set_value("windingRule", Value::Int(WIND_NON_ZERO))?;
    object.set_value("pointTypes", types_val)?;
    object.set_value("numTypes", Value::Int(num_types))?;
    object.set_value("floatCoords", coords_val)?;
    object.set_value("numCoords", Value::Int(num_coords))?;
    Ok(Value::new_object(
        vm.garbage_collector(),
        Reference::Object(object),
    ))
}

/// Allocates and populates a `java/awt/geom/Rectangle2D$Float` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_rect_2d_float<T: Thread + 'static>(
    thread: &Arc<T>,
    bounds: [f32; 4],
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("java/awt/geom/Rectangle2D$Float").await?;
    let mut object = Object::new(class)?;
    object.set_value("x", Value::Float(bounds[0]))?;
    object.set_value("y", Value::Float(bounds[1]))?;
    object.set_value("width", Value::Float(bounds[2]))?;
    object.set_value("height", Value::Float(bounds[3]))?;
    Ok(Value::new_object(
        vm.garbage_collector(),
        Reference::Object(object),
    ))
}

/// Allocates and populates a `java/awt/geom/Point2D$Float` Java object.
///
/// # Errors
///
/// Returns an error if the class cannot be loaded or fields cannot be set.
pub(crate) async fn build_point_2d_float<T: Thread + 'static>(
    thread: &Arc<T>,
    x: f32,
    y: f32,
) -> Result<Value> {
    let vm = thread.vm()?;
    let class = thread.class("java/awt/geom/Point2D$Float").await?;
    let mut object = Object::new(class)?;
    object.set_value("x", Value::Float(x))?;
    object.set_value("y", Value::Float(y))?;
    Ok(Value::new_object(
        vm.garbage_collector(),
        Reference::Object(object),
    ))
}

/// Rasterizes a glyph and writes its contiguous `GlyphInfo + pixels` block into VM native memory.
///
/// # Errors
///
/// Returns an error if native memory allocation fails.
pub(crate) fn rasterize_to_glyph_info_ptr<V: VM + ?Sized>(
    vm: &V,
    ctx: &ScalerContext,
    glyph_code: i32,
    subpixel_offset: (f32, f32),
) -> Result<i64> {
    let Some(glyph_id) = ctx.resolve_glyph_id(glyph_code) else {
        return strikecache::invisible_glyph_pointer(vm);
    };
    let rasterized = ctx.rasterize_glyph(glyph_id, subpixel_offset);
    strikecache::write_glyph_info(
        vm,
        rasterized.advance_x,
        rasterized.advance_y,
        rasterized.width,
        rasterized.height,
        rasterized.row_bytes,
        rasterized.top_left_x,
        rasterized.top_left_y,
        &rasterized.pixels,
    )
}

/// Parses Linux `FontConfig` XML files to detect antialiasing and subpixel RGBA settings.
///
/// Returns a `SunHints.INTVAL_TEXT_ANTIALIAS_*` constant (`1=OFF, 2=ON, 4=LCD_HRGB, 5=LCD_HBGR,
/// 6=LCD_VRGB, 7=LCD_VBGR`), or `2` (`ON`) when no explicit override is configured.
#[cfg(target_family = "unix")]
#[must_use]
pub(crate) fn detect_fontconfig_aa_hint() -> i32 {
    let mut paths = Vec::new();
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join(".config").join("fontconfig").join("fonts.conf"));
        paths.push(home.join(".fonts.conf"));
    }
    paths.push(PathBuf::from("/etc/fonts/local.conf"));
    if let Ok(entries) = std::fs::read_dir("/etc/fonts/conf.d") {
        let mut conf_files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("conf"))
            })
            .collect();
        conf_files.sort();
        paths.extend(conf_files);
    }

    let mut antialias: Option<bool> = None;
    let mut rgba: Option<i32> = None;

    for path in paths {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        parse_fontconfig_aa_xml(&content, &mut antialias, &mut rgba);
    }

    match (antialias, rgba) {
        (Some(false), _) => AA_OFF,
        (_, Some(lcd)) => lcd,
        _ => AA_ON,
    }
}

#[cfg(target_family = "unix")]
fn parse_fontconfig_aa_xml(xml: &str, antialias: &mut Option<bool>, rgba: &mut Option<i32>) {
    let lower = xml.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(edit_pos) = rest.find("<edit") {
        rest = rest.get(edit_pos..).unwrap_or("");
        let Some(end_pos) = rest.find("</edit>") else {
            break;
        };
        let block = rest.get(..end_pos).unwrap_or("");
        rest = rest.get(end_pos + 7..).unwrap_or("");
        if block.contains("name=\"antialias\"") || block.contains("name='antialias'") {
            if block.contains("<bool>false</bool>") {
                *antialias = Some(false);
            } else if block.contains("<bool>true</bool>") {
                *antialias = Some(true);
            }
        } else if block.contains("name=\"rgba\"") || block.contains("name='rgba'") {
            if block.contains("<const>rgb</const>") {
                *rgba = Some(AA_LCD_HRGB);
            } else if block.contains("<const>bgr</const>") {
                *rgba = Some(AA_LCD_HBGR);
            } else if block.contains("<const>vrgb</const>") {
                *rgba = Some(AA_LCD_VRGB);
            } else if block.contains("<const>vbgr</const>") {
                *rgba = Some(AA_LCD_VBGR);
            } else if block.contains("<const>none</const>") {
                *rgba = Some(AA_ON);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Generated by buildMinimalTrueTypeFont in the Java2D shaping conformance fixture.
    const TEST_FONT: &[u8] = include_bytes!("../../../tests/fixtures/RistrettoTestFont.ttf");

    #[test]
    fn discovers_the_same_face_on_disk_and_in_memory() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/RistrettoTestFont.ttf");
        let memory = inspect_font_bytes(&path, TEST_FONT);
        assert_eq!(memory.len(), 1);
        let metadata = memory.first().expect("single SFNT face");
        assert_eq!(metadata.family_name, "RistrettoTestFont");
        assert_eq!(metadata.face_index, 0);
        assert!(inspect_font_bytes(&path, b"ttcf").is_empty());
        assert!(FontFace::from_bytes(Arc::from(TEST_FONT), 1).is_none());
        #[cfg(not(target_family = "wasm"))]
        {
            let disk = inspect_font_file(&path);
            let disk = disk.first().expect("on-disk face");
            assert_eq!(disk.ps_name, metadata.ps_name);
            assert_eq!(disk.full_name, metadata.full_name);
            assert_eq!(disk.weight_class, metadata.weight_class);
        }
    }

    #[test]
    fn rectangular_glyph_preserves_metrics_under_scaling_and_rotation() {
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face");
        let glyph = face.map_char(u32::from('A'));
        assert_eq!(glyph, 2);
        let mut strike = ScalerContext {
            face: Arc::new(face),
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        assert_eq!(strike.glyph_advance(glyph, false), (12.0, 0.0));
        let (segments, points) = strike.glyph_outline(glyph, 3.0, 5.0);
        assert_eq!(segments.first(), Some(&SEG_MOVETO));
        assert_eq!(segments.last(), Some(&SEG_CLOSE));
        let vertices = points.as_chunks::<2>().0;
        for corner in [[4.0, 5.0], [4.0, -9.0], [14.0, -9.0], [14.0, 5.0]] {
            assert!(vertices.contains(&corner), "{vertices:?}");
        }
        assert!(strike.glyph_contour_point(glyph, 0).is_some());
        assert!(strike.glyph_contour_point(glyph, 10).is_none());
        let width = strike.glyph_outline_bounds(glyph)[2];
        strike.boldness = 1.8;
        assert!(strike.glyph_outline_bounds(glyph)[2] > width);
        strike.italic = 0.2;
        assert!(strike.glyph_outline_bounds(glyph)[2] > width);
        strike.glyph_tx = [0.0, 20.0, -20.0, 0.0];
        strike.boldness = 1.0;
        assert_eq!(strike.glyph_advance(glyph, false), (0.0, 12.0));
        strike.inv_dev_tx = [0.0, -1.0, 1.0, 0.0];
        assert_eq!(strike.glyph_advance(glyph, true), (12.0, 0.0));
    }

    #[test]
    fn raster_masks_preserve_monochrome_and_subpixel_coverage() {
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face");
        let mut strike = ScalerContext {
            face: Arc::new(face),
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_OFF,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        let empty = strike.rasterize_glyph(1, (0.0, 0.0)); // space
        assert_eq!(empty.pixels.len(), 0);
        let mono = strike.rasterize_glyph(2, (0.25, 0.0));
        assert!(mono.pixels.contains(&255));
        assert!(mono.pixels.iter().all(|p| *p == 0 || *p == 255));
        assert_eq!(mono.row_bytes, mono.width);
        for (rgb, bgr) in [(AA_LCD_HRGB, AA_LCD_HBGR), (AA_LCD_VRGB, AA_LCD_VBGR)] {
            strike.aa_hint = rgb;
            let forward = strike.rasterize_glyph(2, (0.25, 0.0));
            strike.aa_hint = bgr;
            let reverse = strike.rasterize_glyph(2, (0.25, 0.0));
            assert!(forward.width > 0);
            assert_eq!(forward.row_bytes, forward.width * 3);
            assert_eq!(
                forward.pixels.len(),
                usize::from(forward.row_bytes) * usize::from(forward.height)
            );
            // GlyphList selects RGB or BGR at composition time and shares the strike.
            assert_eq!(forward.pixels, reverse.pixels);
            assert!(
                forward
                    .pixels
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .any(|[r, _, b]| r != b)
            );
        }
    }

    #[test]
    fn shaping_tokens_respect_utf16_run_boundaries() {
        let text = [0x41, 0xd83d, 0xde00, 0xdc00, 0x42];
        let tokens = |start, end| {
            decode_utf16_tokens(&text, start, end)
                .into_iter()
                .map(|t| (t.ch, t.offset, t.len))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tokens(0, 5),
            [('A', 0, 1), ('😀', 1, 2), ('�', 3, 1), ('B', 4, 1)]
        );
        assert_eq!(tokens(1, 2), [('�', 1, 1)]);
        assert_eq!(tokens(2, 3), [('�', 2, 1)]);
        assert_eq!(tokens(5, 9), []);
    }

    #[test]
    fn xlfd_families_preserve_style_and_fallback() {
        for (name, family, style) in [
            (
                "-misc-Fixed-bold-o-normal--13-120-75-75-c-70-iso10646-1",
                "Fixed",
                3,
            ),
            ("-adobe-Times-medium-i-normal", "Times", 2),
            ("-vendor-*-demi-r-normal", "SansSerif", 1),
            (" Dialog ", "Dialog", 0),
        ] {
            assert_eq!(parse_xlfd(name), (family.to_string(), style));
        }
    }

    #[cfg(target_family = "unix")]
    #[test]
    fn fontconfig_edits_override_previous_antialias_and_subpixel_order() {
        let (mut aa, mut rgba) = (None, None);
        for (value, expected) in [
            ("rgb", AA_LCD_HRGB),
            ("bgr", AA_LCD_HBGR),
            ("vrgb", AA_LCD_VRGB),
            ("vbgr", AA_LCD_VBGR),
            ("none", AA_ON),
        ] {
            let xml = format!("<edit name='rgba'><const>{value}</const></edit>");
            parse_fontconfig_aa_xml(&xml, &mut aa, &mut rgba);
            assert_eq!(rgba, Some(expected));
        }
        parse_fontconfig_aa_xml(
            "<edit name='antialias'><bool>true</bool></edit>",
            &mut aa,
            &mut rgba,
        );
        assert_eq!(aa, Some(true));
        parse_fontconfig_aa_xml(
            "<edit name='antialias'><bool>false</bool></edit><edit",
            &mut aa,
            &mut rgba,
        );
        assert_eq!((aa, rgba), (Some(false), Some(AA_ON)));
    }
}
