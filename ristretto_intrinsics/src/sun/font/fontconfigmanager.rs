use ristretto_classfile::JAVA_8;
#[cfg(target_os = "linux")]
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "linux")]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::{Object, Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::VM;
use ristretto_types::{Parameters, Result};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Synthetic fontconfig version reported to `sun.font.FcFontConfiguration`.
const FONTCONFIG_VERSION: i32 = 21400;

/// Number of cache directory slots allocated in `FontConfigManager$FontConfigInfo.cacheDirs`.
const FONTCONFIG_CACHE_DIR_SLOTS: usize = 4;

#[derive(Clone, Debug)]
struct DiscoveredFont {
    family_name: String,
    style_name: String,
    full_name: String,
    font_file: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FontFamilyKind {
    Sans,
    Serif,
    Monospace,
}

impl FontFamilyKind {
    fn from_fc_family(fc_family: &str) -> Self {
        let lower = fc_family.to_ascii_lowercase();
        if lower.contains("mono") {
            Self::Monospace
        } else if lower.contains("serif") && !lower.contains("sans") {
            Self::Serif
        } else {
            Self::Sans
        }
    }
}

/// Discovers existing system font directories containing TrueType or OpenType font files.
#[must_use]
pub(crate) fn discover_font_dirs(java_home: &Path) -> Vec<PathBuf> {
    let mut dirs = BTreeSet::new();
    for path in collect_font_files(java_home) {
        if let Some(parent) = path.parent() {
            dirs.insert(parent.to_path_buf());
        }
    }
    dirs.into_iter().collect()
}

fn candidate_font_roots(java_home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/usr/share/fonts"),
        PathBuf::from("/usr/local/share/fonts"),
    ];
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".local").join("share").join("fonts"));
        roots.push(home.join(".fonts"));
    }
    roots.push(java_home.join("lib").join("fonts"));
    roots.push(java_home.join("jre").join("lib").join("fonts"));
    roots
}

fn collect_font_files(java_home: &Path) -> Vec<PathBuf> {
    let mut ttf_files = Vec::new();
    let mut other_files = Vec::new();
    let mut stack = candidate_font_roots(java_home);
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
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
            if !file_type.is_file() && !file_type.is_symlink() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if ext.eq_ignore_ascii_case("ttf") {
                ttf_files.push(path);
            } else if ext.eq_ignore_ascii_case("ttc") || ext.eq_ignore_ascii_case("otf") {
                other_files.push(path);
            }
        }
    }
    ttf_files.sort();
    other_files.sort();
    if ttf_files.is_empty() {
        other_files
    } else {
        ttf_files
    }
}

fn score_font_path(path: &Path, kind: FontFamilyKind, style: i32) -> i32 {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let full_lower = path.to_string_lossy().to_ascii_lowercase();
    let want_bold = (style & 1) != 0;
    let want_italic = (style & 2) != 0;
    let is_bold = file_name.contains("bold") || file_name.contains("-bd");
    let is_italic = file_name.contains("italic")
        || file_name.contains("oblique")
        || file_name.contains("-it")
        || file_name.contains("-ob");
    let is_variable = file_name.contains('[');
    let is_mono = file_name.contains("mono") || full_lower.contains("mono");
    let is_sans = file_name.contains("sans") || full_lower.contains("sans");
    let is_serif = file_name.contains("serif") && !is_sans;

    let mut score = 0;

    // Prefer classic static TTF fonts (DejaVu/Liberation/FreeFont/Noto) that Java 8-25 parse reliably.
    if Path::new(&file_name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf"))
    {
        score += 40;
    }
    if !is_variable {
        score += 20;
    }
    if file_name.contains("dejavu") {
        score += 50;
    } else if file_name.contains("liberation") {
        score += 45;
    } else if file_name.contains("free") {
        score += 35;
    } else if file_name.contains("ubuntu") {
        score += 25;
    } else if file_name.contains("noto") {
        score += 15;
    }

    match kind {
        FontFamilyKind::Monospace => {
            if is_mono {
                score += 100;
            } else {
                score -= 50;
            }
        }
        FontFamilyKind::Serif => {
            if is_serif && !is_mono {
                score += 100;
            } else if is_mono {
                score -= 60;
            } else {
                score -= 30;
            }
        }
        FontFamilyKind::Sans => {
            if is_sans && !is_mono {
                score += 100;
            } else if is_mono {
                score -= 60;
            } else if is_serif {
                score -= 30;
            }
        }
    }

    if is_bold == want_bold {
        score += 30;
    } else {
        score -= 20;
    }
    if is_italic == want_italic {
        score += 30;
    } else {
        score -= 20;
    }

    // Avoid condensed/fallback/symbol/regional script fonts when generic Latin fonts exist.
    for penalty in [
        "condensed",
        "narrow",
        "math",
        "symbol",
        "emoji",
        "fallback",
        "arabic",
        "hebrew",
        "cjk",
        "music",
        "telugu",
        "georgian",
        "kannada",
        "tifinagh",
        "vai",
        "grantha",
        "meetei",
    ] {
        if file_name.contains(penalty) {
            score -= 80;
        }
    }

    score
}

fn read_be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([*slice.first()?, *slice.get(1)?]))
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

fn decode_name_bytes(bytes: &[u8], platform_id: u16) -> Option<String> {
    if platform_id == 3 || platform_id == 0 {
        if !bytes.len().is_multiple_of(2) {
            return None;
        }
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_be_bytes(chunk))
            .collect();
        let decoded = String::from_utf16_lossy(&units);
        let trimmed = decoded.trim_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    } else if platform_id == 1 {
        let decoded: String = bytes.iter().map(|&b| char::from(b)).collect();
        let trimmed = decoded.trim_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    } else {
        None
    }
}

fn parse_ttf_names(path: &Path) -> Option<(String, String, String)> {
    let bytes = fs::read(path).ok()?;
    let sfnt_offset = if bytes.get(0..4) == Some(b"ttcf") {
        usize::try_from(read_be_u32(&bytes, 12)?).ok()?
    } else {
        0
    };
    let num_tables = usize::from(read_be_u16(&bytes, sfnt_offset.checked_add(4)?)?);
    let mut name_table_offset = None;
    for i in 0..num_tables {
        let record_offset = sfnt_offset
            .checked_add(12)?
            .checked_add(i.checked_mul(16)?)?;
        if bytes.get(record_offset..record_offset.checked_add(4)?) == Some(b"name") {
            name_table_offset =
                Some(usize::try_from(read_be_u32(&bytes, record_offset.checked_add(8)?)?).ok()?);
            break;
        }
    }
    let table_offset = name_table_offset?;
    let count = usize::from(read_be_u16(&bytes, table_offset.checked_add(2)?)?);
    let storage_offset = table_offset.checked_add(usize::from(read_be_u16(
        &bytes,
        table_offset.checked_add(4)?,
    )?))?;

    let mut family: Option<(u8, String)> = None;
    let mut style: Option<(u8, String)> = None;
    let mut full: Option<(u8, String)> = None;

    for i in 0..count {
        let rec = table_offset
            .checked_add(6)?
            .checked_add(i.checked_mul(12)?)?;
        let platform_id = read_be_u16(&bytes, rec)?;
        let language_id = read_be_u16(&bytes, rec.checked_add(4)?)?;
        let name_id = read_be_u16(&bytes, rec.checked_add(6)?)?;
        if !matches!(name_id, 1 | 2 | 4) {
            continue;
        }
        let length = usize::from(read_be_u16(&bytes, rec.checked_add(8)?)?);
        let offset = usize::from(read_be_u16(&bytes, rec.checked_add(10)?)?);
        let start = storage_offset.checked_add(offset)?;
        let end = start.checked_add(length)?;
        let raw = bytes.get(start..end)?;
        let Some(text) = decode_name_bytes(raw, platform_id) else {
            continue;
        };
        let priority = match (platform_id, language_id) {
            (3, 0x0409) => 4,
            (3, _) => 3,
            (0, _) | (1, 0) => 2,
            _ => 1,
        };
        let slot = match name_id {
            1 => &mut family,
            2 => &mut style,
            4 => &mut full,
            _ => continue,
        };
        if slot.as_ref().is_none_or(|(best, _)| priority > *best) {
            *slot = Some((priority, text));
        }
    }

    let family_name = family.map(|(_, s)| s)?;
    let style_name = style.map_or_else(|| "Regular".to_string(), |(_, s)| s);
    let full_name = full.map_or_else(|| family_name.clone(), |(_, s)| s);
    Some((family_name, style_name, full_name))
}

fn font_from_path(path: &Path) -> DiscoveredFont {
    let font_file = path.to_string_lossy().into_owned();
    if let Some((family_name, style_name, full_name)) = parse_ttf_names(path) {
        return DiscoveredFont {
            family_name,
            style_name,
            full_name,
            font_file,
        };
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("SansSerif")
        .to_string();
    DiscoveredFont {
        family_name: stem.clone(),
        style_name: "Regular".to_string(),
        full_name: stem,
        font_file,
    }
}

fn select_font(files: &[PathBuf], kind: FontFamilyKind, style: i32) -> Option<DiscoveredFont> {
    files
        .iter()
        .max_by_key(|path| score_font_path(path, kind, style))
        .map(|path| font_from_path(path))
}

async fn populate_font_config<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let include_fallbacks = parameters.pop_bool()?;
    let fc_comp_font_array = parameters.pop()?;
    let fc_info_obj = parameters.pop()?;
    let _locale_str = parameters.pop_reference()?;

    let vm = thread.vm()?;
    let java_home = vm.java_home().clone();
    let files = collect_font_files(&java_home);
    let dirs = discover_font_dirs(&java_home);

    if !fc_info_obj.is_null() {
        let string_array_class = thread.class("[Ljava/lang/String;").await?;
        let mut cache_dirs = vec![Value::Object(None); FONTCONFIG_CACHE_DIR_SLOTS];
        for (slot, dir) in cache_dirs.iter_mut().zip(dirs.iter()) {
            *slot = dir.to_string_lossy().as_ref().to_object(&thread).await?;
        }
        let cache_dirs_value = Value::new_object(
            vm.garbage_collector(),
            Reference::Array(ristretto_classloader::ObjectArray {
                class: string_array_class,
                elements: cache_dirs,
            }),
        );
        let mut fc_info = fc_info_obj.as_object_mut()?;
        fc_info.set_value("fcVersion", Value::Int(FONTCONFIG_VERSION))?;
        fc_info.set_value("cacheDirs", cache_dirs_value)?;
    }

    if fc_comp_font_array.is_null() || files.is_empty() {
        return Ok(None);
    }

    let comp_elements: Vec<Value> = {
        let (_class, elements) = fc_comp_font_array.as_class_vec_ref()?;
        elements.clone()
    };

    let fc_font_class = thread
        .class("sun/font/FontConfigManager$FontConfigFont")
        .await?;
    let fc_font_array_class = thread
        .class("[Lsun/font/FontConfigManager$FontConfigFont;")
        .await?;

    for element in comp_elements {
        if element.is_null() {
            continue;
        }
        let (fc_family, style) = {
            let object = element.as_object_ref()?;
            let fc_family = object
                .value("fcFamily")
                .ok()
                .and_then(|v| v.as_string().ok())
                .unwrap_or_else(|| "sans".to_string());
            let style = object
                .value("style")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0);
            (fc_family, style)
        };

        let kind = FontFamilyKind::from_fc_family(&fc_family);
        let Some(selected) = select_font(&files, kind, style) else {
            continue;
        };

        let mut fc_font_object = Object::new(fc_font_class.clone())?;
        fc_font_object.set_value("familyName", selected.family_name.to_object(&thread).await?)?;
        fc_font_object.set_value("styleStr", selected.style_name.to_object(&thread).await?)?;
        fc_font_object.set_value("fullName", selected.full_name.to_object(&thread).await?)?;
        fc_font_object.set_value("fontFile", selected.font_file.to_object(&thread).await?)?;
        let first_font =
            Value::new_object(vm.garbage_collector(), Reference::Object(fc_font_object));

        let all_fonts = if include_fallbacks {
            Some(Value::new_object(
                vm.garbage_collector(),
                Reference::Array(ristretto_classloader::ObjectArray {
                    class: fc_font_array_class.clone(),
                    elements: vec![first_font.clone()],
                }),
            ))
        } else {
            None
        };

        let mut object = element.as_object_mut()?;
        object.set_value("firstFont", first_font)?;
        if let Some(all_fonts_value) = all_fonts {
            object.set_value("allFonts", all_fonts_value)?;
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "sun/font/FontConfigManager.getFontConfig(Ljava/lang/String;Lsun/font/FontConfigManager$FontConfigInfo;[Lsun/font/FontConfigManager$FcCompFont;Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub async fn get_font_config<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    populate_font_config(thread, parameters).await
}

#[intrinsic_method(
    "sun/font/FontConfigManager.getFontConfigAASettings(Ljava/lang/String;Ljava/lang/String;)I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_font_config_aa_settings<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _fc_name_str = parameters.pop_reference()?;
    let _locale_str = parameters.pop_reference()?;
    Ok(Some(Value::Int(-1)))
}

#[intrinsic_method(
    "sun/font/FontConfigManager.getFontConfigVersion()I",
    LessThanOrEqual(JAVA_8)
)]
pub fn get_font_config_version<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(FONTCONFIG_VERSION)))
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/font/FontConfigManager.getFontConfig(Ljava/lang/String;Lsun/font/FontConfigManager$FontConfigInfo;[Lsun/font/FontConfigManager$FcCompFont;Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_font_config_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    populate_font_config(thread, parameters).await
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/font/FontConfigManager.getFontConfigAASettings(Ljava/lang/String;Ljava/lang/String;)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_font_config_aasettings_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _fc_name_str = parameters.pop_reference()?;
    let _locale_str = parameters.pop_reference()?;
    Ok(Some(Value::Int(-1)))
}

#[cfg(target_os = "linux")]
#[intrinsic_method(
    "sun/font/FontConfigManager.getFontConfigVersion()I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_font_config_version_linux_ge_v11<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(FONTCONFIG_VERSION)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_font_config() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_font_config(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::from(false),
            ]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_font_config_aa_settings() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_font_config_aa_settings(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(-1)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_font_config_version() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = get_font_config_version(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(FONTCONFIG_VERSION)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_font_config_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_config_linux_ge_v11(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::from(false),
            ]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_font_config_aasettings_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_config_aasettings_linux_ge_v11(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(-1)));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_font_config_version_linux_ge_v11() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_config_version_linux_ge_v11(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::Int(FONTCONFIG_VERSION)));
        Ok(())
    }
}
