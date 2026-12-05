use crate::sun::font::engine::{
    DiscoveredFace, FontEngine, detect_fontconfig_aa_hint, inspect_font_file,
};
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

/// Maximum number of fallback fonts added to `FcCompFont.allFonts`.
const MAX_FALLBACK_FONTS: usize = 8;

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

/// Discovers existing system font directories containing `TrueType` or `OpenType` font files.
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
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !path.is_file() {
                continue;
            }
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

fn score_face(face: &DiscoveredFace, kind: FontFamilyKind, style: i32) -> i32 {
    let file_name = face
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let want_bold = (style & 1) != 0;
    let want_italic = (style & 2) != 0;
    let is_variable = file_name.contains('[');

    let mut score = 0i32;

    if face
        .path
        .extension()
        .and_then(|e| e.to_str())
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
            if face.is_fixed_pitch {
                score += 110;
            } else {
                score -= 50;
            }
        }
        FontFamilyKind::Serif => {
            if face.is_serif && !face.is_fixed_pitch {
                score += 110;
            } else if face.is_fixed_pitch {
                score -= 60;
            } else {
                score -= 30;
            }
        }
        FontFamilyKind::Sans => {
            if face.is_sans && !face.is_fixed_pitch {
                score += 110;
            } else if face.is_fixed_pitch {
                score -= 60;
            } else if face.is_serif {
                score -= 30;
            }
        }
    }

    if face.is_bold == want_bold {
        score += 35;
    } else {
        score -= 25;
    }
    if face.is_italic == want_italic {
        score += 35;
    } else {
        score -= 25;
    }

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

fn to_discovered_font(face: &DiscoveredFace) -> DiscoveredFont {
    DiscoveredFont {
        family_name: face.family_name.clone(),
        style_name: face.style_name.clone(),
        full_name: face.full_name.clone(),
        font_file: face.path.to_string_lossy().into_owned(),
    }
}

fn select_ranked_fonts(
    faces: &[DiscoveredFace],
    kind: FontFamilyKind,
    style: i32,
    max_count: usize,
) -> Vec<DiscoveredFont> {
    let mut scored: Vec<(i32, &DiscoveredFace)> = faces
        .iter()
        .map(|face| (score_face(face, kind, style), face))
        .collect();
    scored.sort_by_key(|&(score, _)| std::cmp::Reverse(score));

    let mut seen_files = ahash::AHashSet::new();
    let mut selected = Vec::new();
    for (_, face) in scored {
        if seen_files.insert(face.path.clone()) {
            selected.push(to_discovered_font(face));
            if selected.len() >= max_count {
                break;
            }
        }
    }
    selected
}

async fn make_fc_font_object<T: Thread + 'static>(
    thread: &Arc<T>,
    fc_font_class: &Arc<ristretto_classloader::Class>,
    font: &DiscoveredFont,
) -> Result<Value> {
    let vm = thread.vm()?;
    let mut fc_font_object = Object::new(fc_font_class.clone())?;
    fc_font_object.set_value("familyName", font.family_name.to_object(thread).await?)?;
    fc_font_object.set_value("styleStr", font.style_name.to_object(thread).await?)?;
    fc_font_object.set_value("fullName", font.full_name.to_object(thread).await?)?;
    fc_font_object.set_value("fontFile", font.font_file.to_object(thread).await?)?;
    Ok(Value::new_object(
        vm.garbage_collector(),
        Reference::Object(fc_font_object),
    ))
}

#[expect(clippy::too_many_lines)]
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

    let engine = FontEngine::for_vm(vm.as_ref())?;
    let catalog = engine.os_catalog(Some(&java_home));
    let mut parsed_faces: Vec<DiscoveredFace> = catalog.faces.clone();
    if parsed_faces.is_empty() {
        for path in &files {
            parsed_faces.extend(inspect_font_file(path));
        }
    }
    if parsed_faces.is_empty() {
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
        let max_count = if include_fallbacks {
            MAX_FALLBACK_FONTS
        } else {
            1
        };
        let ranked = select_ranked_fonts(&parsed_faces, kind, style, max_count);
        let Some(primary) = ranked.first() else {
            continue;
        };
        let first_font = make_fc_font_object(&thread, &fc_font_class, primary).await?;

        let all_fonts = if include_fallbacks {
            let mut elems = Vec::with_capacity(ranked.len());
            elems.push(first_font.clone());
            for fallback in ranked.iter().skip(1) {
                elems.push(make_fc_font_object(&thread, &fc_font_class, fallback).await?);
            }
            Some(Value::new_object(
                vm.garbage_collector(),
                Reference::Array(ristretto_classloader::ObjectArray {
                    class: fc_font_array_class.clone(),
                    elements: elems,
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

fn get_font_config_aa_settings_impl(mut parameters: Parameters) -> Result<Option<Value>> {
    let fc_name_str = parameters.pop()?;
    let _locale_str = parameters.pop()?;
    if fc_name_str.is_null() {
        return Ok(Some(Value::Int(-1)));
    }
    let hint = detect_fontconfig_aa_hint();
    Ok(Some(Value::Int(hint)))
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
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_font_config_aa_settings_impl(parameters)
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
    parameters: Parameters,
) -> Result<Option<Value>> {
    get_font_config_aa_settings_impl(parameters)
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
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )?;
        assert_eq!(result, Some(Value::Int(-1)));

        let locale = "en".to_object(&thread).await?;
        let fc_name = "sans".to_object(&thread).await?;
        let result = get_font_config_aa_settings(thread, Parameters::new(vec![locale, fc_name]))?;
        assert!(matches!(result, Some(Value::Int(v)) if v >= 1));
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
