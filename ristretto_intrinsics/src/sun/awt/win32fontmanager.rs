use crate::sun::font::engine::{DiscoveredFace, FontEngine, inspect_font_file};
use ahash::AHashSet;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::env;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows_sys::Win32::Globalization::GetACP;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
    RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
};

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn system_fonts_dir() -> PathBuf {
    let system_root = env::var("SystemRoot")
        .or_else(|_| env::var("WINDIR"))
        .unwrap_or_else(|_| "C:\\Windows".to_string());
    PathBuf::from(system_root).join("Fonts")
}

/// Enumerates font file paths registered in a Windows Registry `Fonts` key.
#[expect(unsafe_code)]
fn enumerate_registry_fonts(root: HKEY, subkey: &str, fonts_dir: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let subkey_wide = to_wide_null(subkey);
    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: `subkey_wide` is null-terminated UTF-16 and `hkey` is a valid out-pointer.
    let status = unsafe { RegOpenKeyExW(root, subkey_wide.as_ptr(), 0, KEY_READ, &raw mut hkey) };
    if status != ERROR_SUCCESS {
        return paths;
    }

    let mut index = 0u32;
    let mut name_buf = vec![0u16; 512];
    let mut data_buf = vec![0u8; 2048];
    loop {
        let mut name_len = u32::try_from(name_buf.len()).unwrap_or(512);
        let mut data_len = u32::try_from(data_buf.len()).unwrap_or(2048);
        let mut value_type = 0u32;
        // SAFETY: `hkey` is an open registry handle and both buffers match their lengths.
        let res = unsafe {
            RegEnumValueW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &raw mut name_len,
                ptr::null(),
                &raw mut value_type,
                data_buf.as_mut_ptr(),
                &raw mut data_len,
            )
        };
        index = index.saturating_add(1);
        if res == ERROR_NO_MORE_ITEMS {
            break;
        }
        if res != ERROR_SUCCESS || (value_type != REG_SZ && value_type != REG_EXPAND_SZ) {
            continue;
        }
        let byte_len = usize::try_from(data_len).unwrap_or(0).min(data_buf.len());
        let wide: Vec<u16> = data_buf
            .get(..byte_len)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk))
            .take_while(|&ch| ch != 0)
            .collect();
        let Ok(file_str) = String::from_utf16(&wide) else {
            continue;
        };
        let trimmed = file_str.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        let resolved = if path.is_absolute() {
            path
        } else {
            fonts_dir.join(path)
        };
        if resolved.is_file() {
            paths.push(resolved);
        }
    }

    // SAFETY: `hkey` was opened by `RegOpenKeyExW` and is closed once here.
    unsafe {
        RegCloseKey(hkey);
    }
    paths
}

#[expect(unsafe_code)]
fn query_eudc_font_file() -> Option<String> {
    // SAFETY: `GetACP` takes no parameters and returns the current ANSI code page.
    let acp = unsafe { GetACP() };
    let subkey = format!("EUDC\\{acp}");
    let subkey_wide = to_wide_null(&subkey);
    let value_wide = to_wide_null("SystemDefaultEUDCFont");

    let mut hkey: HKEY = ptr::null_mut();
    // SAFETY: `subkey_wide` is null-terminated UTF-16 and `hkey` is a valid out-pointer.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey_wide.as_ptr(),
            0,
            KEY_READ,
            &raw mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }

    let mut value_type = 0u32;
    let mut size = 0u32;
    // SAFETY: `hkey` is open and `value_wide` is null-terminated UTF-16.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_wide.as_ptr(),
            ptr::null(),
            &raw mut value_type,
            ptr::null_mut(),
            &raw mut size,
        )
    };
    if status != ERROR_SUCCESS || (value_type != REG_SZ && value_type != REG_EXPAND_SZ) || size < 2
    {
        // SAFETY: `hkey` was opened by `RegOpenKeyExW` and is closed once.
        unsafe {
            RegCloseKey(hkey);
        }
        return None;
    }

    let mut bytes = vec![0u8; usize::try_from(size).unwrap_or(0)];
    // SAFETY: `bytes` has length matching `size` and `hkey` is valid.
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_wide.as_ptr(),
            ptr::null(),
            &raw mut value_type,
            bytes.as_mut_ptr(),
            &raw mut size,
        )
    };
    // SAFETY: `hkey` was opened by `RegOpenKeyExW` and is closed once.
    unsafe {
        RegCloseKey(hkey);
    }
    if status != ERROR_SUCCESS {
        return None;
    }

    let byte_len = usize::try_from(size).unwrap_or(0).min(bytes.len());
    let chars: Vec<u16> = bytes
        .get(..byte_len)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&chunk| u16::from_le_bytes(chunk))
        .take_while(|&ch| ch != 0)
        .collect();
    let raw = String::from_utf16(&chars).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let resolved = if path.is_absolute() {
        path
    } else {
        system_fonts_dir().join(path)
    };
    Some(resolved.to_string_lossy().into_owned())
}

#[intrinsic_method(
    "sun/awt/Win32FontManager.deRegisterFontWithPlatform(Ljava/lang/String;)V",
    Any
)]
pub fn de_register_font_with_platform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let font_name = parameters.pop()?;
    if !font_name.is_null() {
        let path_str = font_name.as_string()?;
        let vm = thread.vm()?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        engine.unregister_extra_font_file(Path::new(&path_str));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/Win32FontManager.getEUDCFontFile()Ljava/lang/String;", Any)]
pub async fn get_eudcfont_file<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    if let Some(eudc_path) = query_eudc_font_file() {
        let path_obj = eudc_path.as_str().to_object(&thread).await?;
        return Ok(Some(path_obj));
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/awt/Win32FontManager.getFontPath(Z)Ljava/lang/String;", Any)]
pub async fn get_font_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _no_type1 = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    let fonts_dir = system_fonts_dir();
    let path = fonts_dir
        .to_string_lossy()
        .as_ref()
        .to_object(&thread)
        .await?;
    Ok(Some(path))
}

fn collect_windows_fonts<V: VM + ?Sized>(vm: &V, fonts_dir: &Path) -> Result<Vec<DiscoveredFace>> {
    let subkey = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts";
    let mut seen_paths = AHashSet::new();
    let mut faces: Vec<DiscoveredFace> = Vec::new();

    for path in enumerate_registry_fonts(HKEY_LOCAL_MACHINE, subkey, fonts_dir)
        .into_iter()
        .chain(enumerate_registry_fonts(
            HKEY_CURRENT_USER,
            subkey,
            fonts_dir,
        ))
    {
        if seen_paths.insert(path.clone()) {
            faces.extend(inspect_font_file(&path));
        }
    }

    let engine = FontEngine::for_vm(vm)?;
    let catalog = engine.os_catalog(Some(vm.java_home()));
    for face in &catalog.faces {
        if !seen_paths.contains(&face.path) {
            faces.push(face.clone());
        }
    }
    Ok(faces)
}

#[intrinsic_method(
    "sun/awt/Win32FontManager.populateFontFileNameMap0(Ljava/util/HashMap;Ljava/util/HashMap;Ljava/util/HashMap;Ljava/util/Locale;)V",
    Any
)]
pub async fn populate_font_file_name_map0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _locale = parameters.pop()?;
    let family_to_font_list_map = parameters.pop()?;
    let font_to_family_map = parameters.pop()?;
    let font_to_file_map = parameters.pop()?;

    if font_to_file_map.is_null()
        || font_to_family_map.is_null()
        || family_to_font_list_map.is_null()
    {
        return Ok(None);
    }

    let fonts_dir = system_fonts_dir();
    let vm = thread.vm()?;
    let faces = collect_windows_fonts(vm.as_ref(), &fonts_dir)?;

    let hash_map_class = thread.class("java/util/HashMap").await?;
    let map_put = hash_map_class.try_get_method(
        "put",
        "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
    )?;
    let map_get = hash_map_class.try_get_method("get", "(Ljava/lang/Object;)Ljava/lang/Object;")?;
    let array_list_class = thread.class("java/util/ArrayList").await?;
    let list_add = array_list_class.try_get_method("add", "(Ljava/lang/Object;)Z")?;

    let mut seen_full_names = AHashSet::new();
    for face in faces {
        let full_lower = face.full_name.to_ascii_lowercase();
        if full_lower.is_empty() || !seen_full_names.insert(full_lower.clone()) {
            continue;
        }
        let family_lower = face.family_name.to_ascii_lowercase();
        // Relative filename if directly inside %SystemRoot%\Fonts, else full absolute path.
        let file_entry = face.path.strip_prefix(&fonts_dir).map_or_else(
            |_| face.path.to_string_lossy().into_owned(),
            |rel| rel.to_string_lossy().into_owned(),
        );

        let full_lower_obj = full_lower.as_str().to_object(&thread).await?;
        let file_entry_obj = file_entry.as_str().to_object(&thread).await?;
        let family_obj = face.family_name.as_str().to_object(&thread).await?;
        let family_lower_obj = family_lower.as_str().to_object(&thread).await?;
        let full_orig_obj = face.full_name.as_str().to_object(&thread).await?;

        thread
            .execute(
                &hash_map_class,
                &map_put,
                &[
                    font_to_file_map.clone(),
                    full_lower_obj.clone(),
                    file_entry_obj,
                ],
            )
            .await?;
        thread
            .execute(
                &hash_map_class,
                &map_put,
                &[font_to_family_map.clone(), full_lower_obj, family_obj],
            )
            .await?;

        let existing = thread
            .execute(
                &hash_map_class,
                &map_get,
                &[family_to_font_list_map.clone(), family_lower_obj.clone()],
            )
            .await?;
        let list_val = match existing {
            Some(v) if !v.is_null() => v,
            _ => {
                let new_list = thread
                    .object("java/util/ArrayList", "", &[] as &[Value])
                    .await?;
                thread
                    .execute(
                        &hash_map_class,
                        &map_put,
                        &[
                            family_to_font_list_map.clone(),
                            family_lower_obj,
                            new_list.clone(),
                        ],
                    )
                    .await?;
                new_list
            }
        };
        thread
            .execute(&array_list_class, &list_add, &[list_val, full_orig_obj])
            .await?;
    }

    Ok(None)
}

#[intrinsic_method(
    "sun/awt/Win32FontManager.registerFontWithPlatform(Ljava/lang/String;)V",
    Any
)]
pub fn register_font_with_platform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let font_name = parameters.pop()?;
    if !font_name.is_null() {
        let path_str = font_name.as_string()?;
        let vm = thread.vm()?;
        let engine = FontEngine::for_vm(vm.as_ref())?;
        let _ = engine.register_extra_font_file(Path::new(&path_str));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_de_register_font_with_platform() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            de_register_font_with_platform(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_eudcfont_file() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_eudcfont_file(thread, Parameters::default()).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_font_path() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_font_path(thread, Parameters::new(vec![Value::from(false)])).await?;
        assert!(result.is_some());
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_populate_font_file_name_map0() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = populate_font_file_name_map0(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_register_font_with_platform() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result =
            register_font_with_platform(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(result, None);
        Ok(())
    }
}
