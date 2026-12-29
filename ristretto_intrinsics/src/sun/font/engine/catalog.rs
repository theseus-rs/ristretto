//! OS font directory scanning, SFNT/TTC face discovery, XLFD parsing, and `FontConfig` hints.

#![forbid(unsafe_code)]

use super::face::extract_face_metadata;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
use super::{AA_LCD_HBGR, AA_LCD_HRGB, AA_LCD_VBGR, AA_LCD_VRGB, AA_OFF, AA_ON};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use swash::{FontDataRef, FontRef};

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
    #[cfg(any(
        all(target_family = "unix", not(target_os = "macos")),
        target_family = "wasm"
    ))]
    {
        roots.push(PathBuf::from("/usr/share/fonts"));
        roots.push(PathBuf::from("/usr/local/share/fonts"));
        #[cfg(not(target_family = "wasm"))]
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

pub(super) fn normalize_font_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub(super) fn score_named_match(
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

/// Parsed Linux `FontConfig` rendering hints and generic family preference lists.
#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[derive(Clone, Debug)]
pub(crate) struct FontConfigSettings {
    /// `SunHints.INTVAL_TEXT_ANTIALIAS_*` (`1=OFF, 2=ON, 4=LCD_HRGB, 5=LCD_HBGR, 6=LCD_VRGB, 7=LCD_VBGR`).
    pub aa_hint: i32,
    /// Whether `FontConfig` enables hinting (default `true`).
    pub hinting: bool,
    /// `FontConfig` hint style (`"hintnone"`, `"hintslight"`, `"hintmedium"`, `"hintfull"`).
    pub hint_style: String,
    /// Preferred family names for `sans-serif` / `Dialog` in priority order.
    pub prefer_sans: Vec<String>,
    /// Preferred family names for `serif` in priority order.
    pub prefer_serif: Vec<String>,
    /// Preferred family names for `monospace` in priority order.
    pub prefer_mono: Vec<String>,
}

/// Parses Linux `FontConfig` XML files (cached per process) to detect antialiasing, subpixel
/// RGBA order, hinting, and preferred `sans-serif`/`serif`/`monospace` families.
#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[must_use]
pub(crate) fn detect_fontconfig_settings() -> &'static FontConfigSettings {
    static CACHED: OnceLock<FontConfigSettings> = OnceLock::new();
    CACHED.get_or_init(load_fontconfig_settings)
}

/// Parses Linux `FontConfig` XML files to detect antialiasing and subpixel RGBA settings.
///
/// Returns a `SunHints.INTVAL_TEXT_ANTIALIAS_*` constant (`1=OFF, 2=ON, 4=LCD_HRGB, 5=LCD_HBGR,
/// 6=LCD_VRGB, 7=LCD_VBGR`), or `2` (`ON`) when no explicit override is configured.
#[cfg(any(target_family = "unix", target_family = "wasm"))]
#[must_use]
pub(crate) fn detect_fontconfig_aa_hint() -> i32 {
    detect_fontconfig_settings().aa_hint
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
fn load_fontconfig_settings() -> FontConfigSettings {
    let mut conf_files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/etc/fonts/conf.d") {
        conf_files = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("conf"))
            })
            .collect();
        conf_files.sort();
    }

    #[cfg_attr(target_family = "wasm", expect(unused_mut))]
    let mut override_paths: Vec<PathBuf> = vec![PathBuf::from("/etc/fonts/local.conf")];
    #[cfg(not(target_family = "wasm"))]
    if let Some(home) = dirs::home_dir() {
        override_paths.push(home.join(".config").join("fontconfig").join("fonts.conf"));
        override_paths.push(home.join(".fonts.conf"));
    }

    // Apply <edit> rules in precedence order (conf.d ascending, then local.conf, then user conf).
    let mut antialias: Option<bool> = None;
    let mut rgba: Option<i32> = None;
    let mut hinting: Option<bool> = None;
    let mut hint_style: Option<String> = None;
    let mut prefer_sans = Vec::new();
    let mut prefer_serif = Vec::new();
    let mut prefer_mono = Vec::new();

    // Parse user & local alias <prefer> rules first so user preferences rank ahead of system defaults.
    for path in override_paths.iter().rev() {
        if let Ok(content) = std::fs::read_to_string(path) {
            parse_fontconfig_alias_xml(
                &content,
                &mut prefer_sans,
                &mut prefer_serif,
                &mut prefer_mono,
            );
        }
    }
    for path in &conf_files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        parse_fontconfig_aa_xml(&content, &mut antialias, &mut rgba);
        parse_fontconfig_hint_xml(&content, &mut hinting, &mut hint_style);
        parse_fontconfig_alias_xml(
            &content,
            &mut prefer_sans,
            &mut prefer_serif,
            &mut prefer_mono,
        );
    }
    for path in &override_paths {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        parse_fontconfig_aa_xml(&content, &mut antialias, &mut rgba);
        parse_fontconfig_hint_xml(&content, &mut hinting, &mut hint_style);
    }

    let aa_hint = match (antialias, rgba) {
        (Some(false), _) => AA_OFF,
        (_, Some(lcd)) => lcd,
        _ => AA_ON,
    };
    FontConfigSettings {
        aa_hint,
        hinting: hinting.unwrap_or(true),
        hint_style: hint_style.unwrap_or_else(|| "hintslight".to_string()),
        prefer_sans,
        prefer_serif,
        prefer_mono,
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
fn for_each_unconditional_edit(xml_lower: &str, mut f: impl FnMut(&str)) {
    let mut scan_edits = |section: &str| {
        let mut rest = section;
        while let Some(edit_pos) = rest.find("<edit") {
            rest = rest.get(edit_pos..).unwrap_or("");
            let Some(end_pos) = rest.find("</edit>") else {
                break;
            };
            let block = rest.get(..end_pos).unwrap_or("");
            rest = rest.get(end_pos + 7..).unwrap_or("");
            f(block);
        }
    };
    if xml_lower.contains("<match") {
        let mut rest = xml_lower;
        while let Some(match_pos) = rest.find("<match") {
            rest = rest.get(match_pos..).unwrap_or("");
            let Some(end_pos) = rest.find("</match>") else {
                break;
            };
            let block = rest.get(..end_pos).unwrap_or("");
            rest = rest.get(end_pos + 8..).unwrap_or("");
            // Skip font/language/size-conditional rules like 20-unhint-small-dejavu-sans.conf.
            if block.contains("<test") {
                continue;
            }
            scan_edits(block);
        }
    } else {
        scan_edits(xml_lower);
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
fn parse_fontconfig_hint_xml(
    xml: &str,
    hinting: &mut Option<bool>,
    hint_style: &mut Option<String>,
) {
    let lower = xml.to_ascii_lowercase();
    for_each_unconditional_edit(&lower, |block| {
        if block.contains("name=\"hinting\"") || block.contains("name='hinting'") {
            if block.contains("<bool>false</bool>") {
                *hinting = Some(false);
            } else if block.contains("<bool>true</bool>") {
                *hinting = Some(true);
            }
        } else if block.contains("name=\"hintstyle\"") || block.contains("name='hintstyle'") {
            for style in ["hintnone", "hintslight", "hintmedium", "hintfull"] {
                if block.contains(&format!("<const>{style}</const>")) {
                    *hint_style = Some(style.to_string());
                    break;
                }
            }
        }
    });
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
fn parse_fontconfig_alias_xml(
    xml: &str,
    prefer_sans: &mut Vec<String>,
    prefer_serif: &mut Vec<String>,
    prefer_mono: &mut Vec<String>,
) {
    let mut rest = xml;
    while let Some(alias_pos) = rest.find("<alias") {
        rest = rest.get(alias_pos..).unwrap_or("");
        let Some(end_pos) = rest.find("</alias>") else {
            break;
        };
        let block = rest.get(..end_pos).unwrap_or("");
        rest = rest.get(end_pos + 8..).unwrap_or("");

        // Only consider <alias><family>generic</family><prefer>...</prefer></alias>.
        let Some(prefer_pos) = block.find("<prefer>") else {
            continue;
        };
        let Some(prefer_end) = block.find("</prefer>") else {
            continue;
        };
        if prefer_end <= prefer_pos {
            continue;
        }
        let header = block.get(..prefer_pos).unwrap_or("");
        let target_list = if header.contains("<family>sans-serif</family>")
            || header.contains("<family>sans</family>")
        {
            prefer_sans as &mut Vec<String>
        } else if header.contains("<family>serif</family>") {
            prefer_serif as &mut Vec<String>
        } else if header.contains("<family>monospace</family>") {
            prefer_mono as &mut Vec<String>
        } else {
            continue;
        };
        let mut pref = block.get(prefer_pos + 8..prefer_end).unwrap_or("");
        while let Some(fstart) = pref.find("<family>") {
            pref = pref.get(fstart + 8..).unwrap_or("");
            let Some(fend) = pref.find("</family>") else {
                break;
            };
            let fam = pref.get(..fend).unwrap_or("").trim();
            pref = pref.get(fend + 9..).unwrap_or("");
            if !fam.is_empty() && !target_list.iter().any(|s| s.eq_ignore_ascii_case(fam)) {
                target_list.push(fam.to_string());
            }
        }
    }
}

#[cfg(any(target_family = "unix", target_family = "wasm"))]
fn parse_fontconfig_aa_xml(xml: &str, antialias: &mut Option<bool>, rgba: &mut Option<i32>) {
    let lower = xml.to_ascii_lowercase();
    for_each_unconditional_edit(&lower, |block| {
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
    });
}

#[cfg(test)]
mod tests {
    use super::super::{FontFace, TEST_FONT};
    use super::*;
    use std::sync::Arc;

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

    #[test]
    fn test_scan_and_inspect_font_file_corrupt_and_ttc() {
        let dir = tempfile::tempdir_in(crate::properties::host_temp_dir()).expect("tempdir");
        let fonts_dir = dir.path().join("lib").join("fonts");
        let nested_dir = fonts_dir.join("nested");
        std::fs::create_dir_all(&nested_dir).expect("mkdir");

        // Ignored files: no extension, non-font extension
        std::fs::write(fonts_dir.join("README"), b"ignore").expect("write");
        std::fs::write(fonts_dir.join("notes.txt"), b"ignore").expect("write");
        // Corrupt .ttf files exercising every early-return branch of inspect_font_file
        std::fs::write(fonts_dir.join("short.ttf"), b"1234").expect("write");
        std::fs::write(fonts_dir.join("trunc_ttc.ttc"), b"ttcf\0\x01\0\0\0\0\0\x02")
            .expect("write");
        let zero_tables: [u8; 12] = [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        std::fs::write(fonts_dir.join("zero_tables.ttf"), zero_tables).expect("write");
        let trunc_recs: [u8; 16] = [0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        std::fs::write(fonts_dir.join("trunc_recs.ttf"), trunc_recs).expect("write");

        // Valid SFNT table header with 1 unknown tag -> picked.is_empty()
        let mut no_meta = Vec::new();
        no_meta.extend_from_slice(&[0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        no_meta.extend_from_slice(b"ZZZZ");
        no_meta.extend_from_slice(&0u32.to_be_bytes());
        no_meta.extend_from_slice(&28u32.to_be_bytes());
        no_meta.extend_from_slice(&4u32.to_be_bytes());
        no_meta.extend_from_slice(&[0u8; 4]);
        std::fs::write(fonts_dir.join("no_meta.ttf"), no_meta).expect("write");

        // Valid SFNT table header with zero-length head + truncated name table
        let mut bad_tables = Vec::new();
        bad_tables.extend_from_slice(&[0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0]);
        bad_tables.extend_from_slice(b"head");
        bad_tables.extend_from_slice(&[0u8; 12]); // length 0 -> skipped
        bad_tables.extend_from_slice(b"name");
        bad_tables.extend_from_slice(&0u32.to_be_bytes());
        bad_tables.extend_from_slice(&100u32.to_be_bytes());
        bad_tables.extend_from_slice(&20u32.to_be_bytes()); // out of bounds -> read_exact err
        std::fs::write(fonts_dir.join("bad_tables.ttf"), bad_tables).expect("write");

        // Valid single TTF and valid 1-face TTC wrapping TEST_FONT (shifting table offsets by +16)
        std::fs::write(nested_dir.join("good.ttf"), TEST_FONT).expect("write");
        let mut ttc = Vec::new();
        ttc.extend_from_slice(b"ttcf");
        ttc.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttc.extend_from_slice(&1u32.to_be_bytes());
        ttc.extend_from_slice(&16u32.to_be_bytes()); // face 0 offset = 16
        let mut shifted = TEST_FONT.to_vec();
        let num_tables = usize::from(u16::from_be_bytes([
            shifted.get(4).copied().unwrap_or(0),
            shifted.get(5).copied().unwrap_or(0),
        ]));
        for i in 0..num_tables {
            let off_pos = 12 + i * 16 + 8;
            if let Some(slot) = shifted.get_mut(off_pos..off_pos + 4)
                && let Ok(bytes) = <[u8; 4]>::try_from(&*slot)
            {
                let old = u32::from_be_bytes(bytes);
                slot.copy_from_slice(&(old + 16).to_be_bytes());
            }
        }
        ttc.extend_from_slice(&shifted);
        let ttc_path = fonts_dir.join("collection.ttc");
        std::fs::write(&ttc_path, &ttc).expect("write");

        assert!(inspect_font_file(Path::new("/nonexistent/font.ttf")).is_empty());
        let ttc_faces = inspect_font_file(&ttc_path);
        assert_eq!(1, ttc_faces.len());

        let catalog = OsFontCatalog::scan(Some(dir.path()));
        assert!(
            catalog
                .faces
                .iter()
                .any(|f| f.family_name == "RistrettoTestFont")
        );
    }

    #[test]
    fn test_score_named_match_all_tiers() {
        let make_face = |fam: &str, full: &str, ps: &str, fixed: bool, serif: bool, sans: bool| {
            DiscoveredFace {
                path: PathBuf::from("test.ttf"),
                face_index: 0,
                family_name: fam.to_string(),
                style_name: "Regular".to_string(),
                full_name: full.to_string(),
                ps_name: ps.to_string(),
                weight_class: 400,
                is_bold: false,
                is_italic: false,
                is_fixed_pitch: fixed,
                is_serif: serif,
                is_sans: sans,
            }
        };

        let sans = make_face(
            "DejaVu Sans",
            "DejaVu Sans Book",
            "DejaVuSans",
            false,
            false,
            true,
        );
        let mono = make_face(
            "Courier New",
            "Courier New",
            "CourierNew",
            true,
            false,
            false,
        );
        let serif = make_face(
            "Times New Roman",
            "Times New Roman",
            "TimesNR",
            false,
            true,
            false,
        );
        let hidden = make_face(".SFNS", ".SFNS Regular", ".SFNS", false, false, true);

        // Exact full, normalized full, exact family, normalized family, substring
        assert!(score_named_match(&sans, "DejaVu Sans Book", false, false) > 1000);
        assert!(score_named_match(&sans, "DejaVu-Sans_Book", false, false) > 900);
        assert!(score_named_match(&sans, "DejaVu Sans", false, false) > 750);
        assert!(score_named_match(&sans, "DejaVu-Sans", false, false) > 700);
        assert!(score_named_match(&sans, "DejaVu", false, false) > 400);

        // Logical fallbacks: mono, serif, sans + reliable Latin boost
        assert!(score_named_match(&mono, "Monospaced", false, false) > 250);
        assert!(score_named_match(&serif, "Serif", false, false) > 250);
        assert!(score_named_match(&sans, "Dialog", false, false) > 280);

        // Hidden family penalty & style mismatch penalty
        assert!(score_named_match(&hidden, "Unknown", true, true) < 0);
    }

    #[cfg(target_family = "unix")]
    #[test]
    fn test_fontconfig_hint_alias_and_detect_helpers() {
        let _ = detect_fontconfig_aa_hint();

        // Hinting XML: conditional <match><test> skipped, unconditional <match> applied, bare <edit>
        let (mut hinting, mut style) = (None, None);
        let xml = concat!(
            "<match><test name='family'><string>Foo</string></test>",
            "<edit name='hinting'><bool>false</bool></edit></match>",
            "<match><edit name=\"hinting\"><bool>true</bool></edit>",
            "<edit name=\"hintstyle\"><const>hintfull</const></edit></match>",
            "<match unclosed"
        );
        parse_fontconfig_hint_xml(xml, &mut hinting, &mut style);
        assert_eq!(Some(true), hinting);
        assert_eq!(Some("hintfull".to_string()), style);

        parse_fontconfig_hint_xml(
            "<edit name='hinting'><bool>false</bool></edit>",
            &mut hinting,
            &mut style,
        );
        assert_eq!(Some(false), hinting);

        // Alias XML: sans-serif, serif, monospace, unknown, malformed/duplicates
        let (mut sans, mut serif, mut mono) = (Vec::new(), Vec::new(), Vec::new());
        let alias_xml = concat!(
            "<alias><family>sans-serif</family><prefer><family>DejaVu Sans</family><family>DejaVu Sans</family><family></family><family>unclosed</prefer></alias>",
            "<alias><family>serif</family><prefer><family>DejaVu Serif</family></prefer></alias>",
            "<alias><family>monospace</family><prefer><family>DejaVu Sans Mono</family></prefer></alias>",
            "<alias><family>fantasy</family><prefer><family>Ignored</family></prefer></alias>",
            "<alias><family>sans</family></alias>",
            "<alias><family>sans</family><prefer>no close</alias>",
            "<alias><family>sans</family></prefer><prefer></alias>",
            "<alias unclosed"
        );
        parse_fontconfig_alias_xml(alias_xml, &mut sans, &mut serif, &mut mono);
        assert_eq!(vec!["DejaVu Sans".to_string()], sans);
        assert_eq!(vec!["DejaVu Serif".to_string()], serif);
        assert_eq!(vec!["DejaVu Sans Mono".to_string()], mono);
    }
}
