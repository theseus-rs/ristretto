#[cfg(not(target_family = "wasm"))]
use crate::sun::security::pkcs11::ffi::secmod_state;
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(not(target_family = "wasm"))]
use ristretto_types::JavaObject;
use ristretto_types::{JavaError, Parameters, Result, Thread};
use std::sync::Arc;

#[cfg(not(target_family = "wasm"))]
#[expect(
    unsafe_code,
    reason = "NSS Secmod dynamically probes and invokes NSS C library entrypoints"
)]
mod native {
    use crate::sun::security::pkcs11::ffi::{NssLibrary, SecmodModuleList};
    use libloading::Library;
    use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};

    type FnNssVersionCheck = unsafe extern "C" fn(*const c_char) -> c_int;
    type FnNssInitialize = unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        c_uint,
    ) -> c_int;
    type FnPk11GetSlotId = unsafe extern "C" fn(*const c_void) -> c_ulong;
    type FnSecmodGetDefaultModuleList = unsafe extern "C" fn() -> *const SecmodModuleList;

    const NSS_INIT_READONLY: u32 = 0x01;
    const NSS_INIT_NOCERTDB: u32 = 0x02;
    const NSS_INIT_NOMODDB: u32 = 0x04;
    const NSS_INIT_FORCEOPEN: u32 = 0x08;
    const NSS_INIT_NOROOTINIT: u32 = 0x10;
    const NSS_INIT_OPTIMIZESPACE: u32 = 0x20;

    pub(super) fn open_already_loaded(name: &str) -> Option<Library> {
        #[cfg(unix)]
        {
            // SAFETY: Probes already-loaded shared objects via RTLD_NOLOAD without loading new code.
            let lib = unsafe {
                libloading::os::unix::Library::open(Some(name), libc::RTLD_LAZY | libc::RTLD_NOLOAD)
            }
            .ok()?;
            Some(Library::from(lib))
        }
        #[cfg(windows)]
        {
            let lib = libloading::os::windows::Library::open_already_loaded(name).ok()?;
            Some(Library::from(lib))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = name;
            None
        }
    }

    pub(super) fn load_library(name: &str) -> Result<Library, String> {
        // SAFETY: Loads the requested NSS shared library.
        unsafe { Library::new(name) }.map_err(|e| e.to_string())
    }

    pub(super) fn version_check(lib: &NssLibrary, min_version: &str) -> Option<bool> {
        // SAFETY: Resolves `NSS_VersionCheck` in the loaded NSS library.
        let func = unsafe {
            *lib.library
                .get::<FnNssVersionCheck>(b"NSS_VersionCheck\0")
                .ok()?
        };
        let c_ver = CString::new(min_version).ok()?;
        // SAFETY: `c_ver` is a valid NUL-terminated C string.
        let res = unsafe { func(c_ver.as_ptr()) };
        Some(res != 0)
    }

    pub(super) fn initialize(
        lib: &NssLibrary,
        function_name: &str,
        config_dir: Option<&str>,
        optimize_space: bool,
    ) -> Option<bool> {
        // OpenJDK always looks up `NSS_Initialize` regardless of `function_name`.
        // SAFETY: Resolves `NSS_Initialize` in the loaded NSS library.
        let func = unsafe {
            *lib.library
                .get::<FnNssInitialize>(b"NSS_Initialize\0")
                .ok()?
        };
        let mut flags: u32 = if optimize_space {
            NSS_INIT_OPTIMIZESPACE
        } else {
            0
        };
        let (cfg_str, secmod_str) = match function_name {
            "NSS_Init" => {
                flags |= NSS_INIT_READONLY;
                let cfg = config_dir.unwrap_or("");
                let secmod = if cfg.starts_with("sql:") {
                    "pkcs11.txt"
                } else {
                    "secmod.db"
                };
                (cfg, secmod)
            }
            "NSS_InitReadWrite" => {
                let cfg = config_dir.unwrap_or("");
                let secmod = if cfg.starts_with("sql:") {
                    "pkcs11.txt"
                } else {
                    "secmod.db"
                };
                (cfg, secmod)
            }
            "NSS_NoDB_Init" => {
                flags |=
                    NSS_INIT_NOCERTDB | NSS_INIT_NOMODDB | NSS_INIT_FORCEOPEN | NSS_INIT_NOROOTINIT;
                ("", "")
            }
            _ => return Some(false),
        };
        let c_cfg = CString::new(cfg_str).ok()?;
        let c_empty = CString::new("").ok()?;
        let c_secmod = CString::new(secmod_str).ok()?;
        // SAFETY: All C strings remain alive for the duration of `NSS_Initialize`.
        let res = unsafe {
            func(
                c_cfg.as_ptr(),
                c_empty.as_ptr(),
                c_empty.as_ptr(),
                c_secmod.as_ptr(),
                flags,
            )
        };
        Some(res == 0)
    }

    pub(super) struct ScannedSecmodEntry {
        pub(super) dll_name: Option<String>,
        pub(super) common_name: Option<String>,
        pub(super) slot_index: i32,
        pub(super) slot_id: i32,
    }

    pub(super) enum ModuleListResult {
        MissingSymbol(&'static str),
        Empty,
        Entries(Vec<ScannedSecmodEntry>),
    }

    pub(super) fn get_module_list(lib: &NssLibrary) -> ModuleListResult {
        // SAFETY: Resolves `SECMOD_GetDefaultModuleList` in the loaded NSS library.
        let Ok(func) = (unsafe {
            lib.library
                .get::<FnSecmodGetDefaultModuleList>(b"SECMOD_GetDefaultModuleList\0")
                .map(|sym| *sym)
        }) else {
            return ModuleListResult::MissingSymbol("SECMOD_GetDefaultModuleList");
        };
        // SAFETY: Calls NSS `SECMOD_GetDefaultModuleList`.
        let mut node_ptr = unsafe { func() };
        if node_ptr.is_null() {
            return ModuleListResult::Empty;
        }

        // SAFETY: The NSS accessor accepts a slot from a module owned by this library.
        let Ok(get_slot_id) = (unsafe { lib.library.get::<FnPk11GetSlotId>(b"PK11_GetSlotID\0") })
        else {
            return ModuleListResult::MissingSymbol("PK11_GetSlotID");
        };
        let mut entries = Vec::new();
        while !node_ptr.is_null() {
            // SAFETY: `node_ptr` points to a valid `SecmodModuleList` node.
            let node = unsafe { &*node_ptr };
            let mod_ptr = node.module;
            if !mod_ptr.is_null() {
                // SAFETY: `mod_ptr` points to a valid `SecmodModule`.
                let module = unsafe { &*mod_ptr };
                let dll_name = if module.dll_name.is_null() {
                    None
                } else {
                    // SAFETY: `dll_name` is a NUL-terminated C string.
                    Some(
                        unsafe { CStr::from_ptr(module.dll_name) }
                            .to_string_lossy()
                            .into_owned(),
                    )
                };
                let common_name = if module.common_name.is_null() {
                    None
                } else {
                    // SAFETY: `common_name` is a NUL-terminated C string.
                    Some(
                        unsafe { CStr::from_ptr(module.common_name) }
                            .to_string_lossy()
                            .into_owned(),
                    )
                };
                let slot_count = usize::try_from(module.slot_count).unwrap_or(0);
                if slot_count > 0 && !module.slots.is_null() {
                    for slot_idx in 0..slot_count {
                        // SAFETY: `slot_idx < slot_count`.
                        let slot_ptr = unsafe { *module.slots.add(slot_idx) };
                        if slot_ptr.is_null() {
                            continue;
                        }
                        // SAFETY: The non-null slot belongs to the module in this NSS library.
                        let slot_id = unsafe { get_slot_id(slot_ptr) };
                        // JDK-8265462 filter: internal softoken only exposes slots 1, 2, and 3.
                        if dll_name.is_none() && !matches!(slot_id, 1..=3) {
                            continue;
                        }
                        let raw_slot_id = i32::try_from(slot_id).unwrap_or(0);
                        let slot_position = i32::try_from(slot_idx).unwrap_or(0);
                        entries.push(ScannedSecmodEntry {
                            dll_name: dll_name.clone(),
                            common_name: common_name.clone(),
                            slot_index: slot_position,
                            slot_id: raw_slot_id,
                        });
                    }
                }
            }
            node_ptr = node.next;
        }
        ModuleListResult::Entries(entries)
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/Secmod.nssGetLibraryHandle(Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn nss_get_library_handle<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lib_name = Value::Object(parameters.pop_reference()?);
    if lib_name.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let name = lib_name.as_string()?;
        let Some(lib) = native::open_already_loaded(&name) else {
            return Ok(Some(Value::Long(0)));
        };
        let handle = secmod_state(thread.as_ref())?.insert(lib);
        Ok(Some(Value::Long(handle)))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = thread;
        Ok(Some(Value::Long(0)))
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/Secmod.nssGetModuleList(JLjava/lang/String;)Ljava/lang/Object;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn nss_get_module_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let lib_dir = Value::Object(parameters.pop_reference()?);
    let handle = parameters.pop_long()?;
    #[cfg(not(target_family = "wasm"))]
    {
        let Some(lib) = secmod_state(thread.as_ref())?.get(handle) else {
            return Err(JavaError::NullPointerException(Some(
                "Symbol not found: SECMOD_GetDefaultModuleList".to_string(),
            ))
            .into());
        };
        let entries = match native::get_module_list(&lib) {
            native::ModuleListResult::MissingSymbol(name) => {
                return Err(JavaError::NullPointerException(Some(format!(
                    "Symbol not found: {name}"
                )))
                .into());
            }
            native::ModuleListResult::Empty => return Ok(Some(Value::Object(None))),
            native::ModuleListResult::Entries(entries) => entries,
        };

        let list_class = thread.class("java/util/ArrayList").await?;
        let add_method = list_class.try_get_method("add", "(Ljava/lang/Object;)Z")?;
        let list = thread.object("java/util/ArrayList", "", &[]).await?;
        for entry in entries {
            let dll_val = match entry.dll_name {
                Some(s) => s.to_object(&thread).await?,
                None => Value::Object(None),
            };
            let common_val = match entry.common_name {
                Some(s) => s.to_object(&thread).await?,
                None => Value::Object(None),
            };
            let mod_obj = thread
                .object(
                    "sun/security/pkcs11/Secmod$Module",
                    "Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;II",
                    &[
                        lib_dir.clone(),
                        dll_val,
                        common_val,
                        Value::Int(entry.slot_index),
                        Value::Int(entry.slot_id),
                    ],
                )
                .await?;
            let _ = thread
                .execute(&list_class, &add_method, &[list.clone(), mod_obj])
                .await?;
        }
        Ok(Some(list))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, lib_dir, handle);
        Err(JavaError::NullPointerException(Some(
            "Symbol not found: SECMOD_GetDefaultModuleList".to_string(),
        ))
        .into())
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/Secmod.nssInitialize(Ljava/lang/String;JLjava/lang/String;Z)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn nss_initialize<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let optimize_space = parameters.pop_bool()?;
    let config_dir = Value::Object(parameters.pop_reference()?);
    let handle = parameters.pop_long()?;
    let function_name = Value::Object(parameters.pop_reference()?);

    if function_name.is_null() {
        return Err(
            JavaError::NullPointerException(Some("functionName is null".to_string())).into(),
        );
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let fn_str = function_name.as_string()?;
        let cfg_str = if config_dir.is_null() {
            None
        } else {
            Some(config_dir.as_string()?)
        };
        let Some(lib) = secmod_state(thread.as_ref())?.get(handle) else {
            return Err(JavaError::NullPointerException(Some(
                "Symbol not found: NSS_Initialize".to_string(),
            ))
            .into());
        };
        let Some(ok) = native::initialize(&lib, &fn_str, cfg_str.as_deref(), optimize_space) else {
            return Err(JavaError::NullPointerException(Some(
                "Symbol not found: NSS_Initialize".to_string(),
            ))
            .into());
        };
        Ok(Some(Value::from(ok)))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, optimize_space, config_dir, handle, function_name);
        Err(
            JavaError::NullPointerException(Some("Symbol not found: NSS_Initialize".to_string()))
                .into(),
        )
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/Secmod.nssLoadLibrary(Ljava/lang/String;)J",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn nss_load_library<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_val = Value::Object(parameters.pop_reference()?);
    if name_val.is_null() {
        return Err(
            JavaError::NullPointerException(Some("library name is null".to_string())).into(),
        );
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let name = name_val.as_string()?;
        let lib = native::load_library(&name).map_err(JavaError::IoException)?;
        let handle = secmod_state(thread.as_ref())?.insert(lib);
        Ok(Some(Value::Long(handle)))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, name_val);
        Err(
            JavaError::IoException("NSS libraries are not supported on WebAssembly".to_string())
                .into(),
        )
    }
}

#[intrinsic_method(
    "sun/security/pkcs11/Secmod.nssVersionCheck(JLjava/lang/String;)Z",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn nss_version_check<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let version = Value::Object(parameters.pop_reference()?);
    let handle = parameters.pop_long()?;
    if version.is_null() {
        return Err(JavaError::NullPointerException(Some("version is null".to_string())).into());
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let ver_str = version.as_string()?;
        let Some(lib) = secmod_state(thread.as_ref())?.get(handle) else {
            return Err(JavaError::NullPointerException(Some(
                "Symbol not found: NSS_VersionCheck".to_string(),
            ))
            .into());
        };
        let Some(ok) = native::version_check(&lib, &ver_str) else {
            return Err(JavaError::NullPointerException(Some(
                "Symbol not found: NSS_VersionCheck".to_string(),
            ))
            .into());
        };
        Ok(Some(Value::from(ok)))
    }
    #[cfg(target_family = "wasm")]
    {
        let _ = (thread, version, handle);
        Err(
            JavaError::NullPointerException(Some("Symbol not found: NSS_VersionCheck".to_string()))
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_family = "wasm")]
    use ristretto_types::JavaObject;

    #[tokio::test]
    async fn test_nss_error_and_null_paths() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;

        let h_null =
            nss_get_library_handle(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(h_null, Some(Value::Long(0)));

        let missing_name = "nonexistent_nss3_ristretto_test".to_object(&thread).await?;
        let h_missing =
            nss_get_library_handle(thread.clone(), Parameters::new(vec![missing_name.clone()]))?;
        assert_eq!(h_missing, Some(Value::Long(0)));

        assert!(nss_load_library(thread.clone(), Parameters::new(vec![missing_name])).is_err());
        assert!(
            nss_version_check(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), "3.7".to_object(&thread).await?]),
            )
            .is_err()
        );
        assert!(
            nss_initialize(
                thread.clone(),
                Parameters::new(vec![
                    "NSS_NoDB_Init".to_object(&thread).await?,
                    Value::Long(0),
                    Value::Object(None),
                    Value::from(false),
                ]),
            )
            .is_err()
        );
        assert!(
            nss_get_module_list(
                thread,
                Parameters::new(vec![Value::Long(0), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
