use ahash::AHashMap;
use parking_lot::RwLock;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    DesktopAction, FileDialogMode, FileDialogRequest, JavaObject, Parameters, Result, Thread, VM,
};
use std::sync::Arc;

#[derive(Clone, Debug)]
struct MuffinEntry {
    data: Vec<u8>,
    max_size: usize,
    tag: i32,
}

#[derive(Debug, Default)]
struct JnlpPersistenceState {
    entries: RwLock<AHashMap<String, MuffinEntry>>,
}

impl JnlpPersistenceState {
    fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.showDocument(Ljava/lang/String;)Z",
    Any
)]
pub fn show_document<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let url_val = parameters.pop()?;
    if url_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let url = url_val.as_string()?;
    let vm = thread.vm()?;
    let ok = vm
        .display_backend()
        .is_some_and(|b| b.desktop_action(DesktopAction::Browse(url)).is_ok());
    Ok(Some(Value::from(ok)))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.showOpenFileDialog(Ljava/lang/String;[Ljava/lang/String;Z)[Ljava/lang/String;",
    Any
)]
pub async fn show_open_file_dialog<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let multi = parameters.pop_bool()?;
    let exts_val = parameters.pop()?;
    let hint_val = parameters.pop()?;
    let vm = thread.vm()?;
    let Some(backend) = vm.display_backend() else {
        return Ok(Some(Value::Object(None)));
    };
    let directory = (!hint_val.is_null())
        .then(|| hint_val.as_string().ok())
        .flatten();
    let mut filters = Vec::new();
    if !exts_val.is_null()
        && let Ok((_cls, arr)) = exts_val.as_class_vec_ref()
    {
        let exts: Vec<String> = arr
            .iter()
            .filter_map(|v| (!v.is_null()).then(|| v.as_string().ok()).flatten())
            .collect();
        if !exts.is_empty() {
            filters.push(("Allowed Files".to_string(), exts));
        }
    }
    let req = FileDialogRequest {
        title: "Open File".to_string(),
        mode: if multi {
            FileDialogMode::OpenMultiple
        } else {
            FileDialogMode::Open
        },
        directory,
        default_file: None,
        filters,
        parent: None,
    };
    let Ok(Some(files)) = backend.show_file_dialog(req) else {
        return Ok(Some(Value::Object(None)));
    };
    let mut paths = Vec::with_capacity(files.len());
    for f in files {
        if let Some(p) = &f.path {
            if let Some(policy) = vm.sandbox_policy() {
                policy.allow_read_path(p);
            }
            paths.push(p.as_str().to_object(&thread).await?);
        }
    }
    let str_arr = vm.class("[Ljava/lang/String;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((str_arr, paths))?,
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.showSaveFileDialog(Ljava/lang/String;[Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn show_save_file_dialog<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_val = parameters.pop()?;
    let exts_val = parameters.pop()?;
    let hint_val = parameters.pop()?;
    let vm = thread.vm()?;
    let Some(backend) = vm.display_backend() else {
        return Ok(Some(Value::Object(None)));
    };
    let directory = (!hint_val.is_null())
        .then(|| hint_val.as_string().ok())
        .flatten();
    let default_file = (!name_val.is_null())
        .then(|| name_val.as_string().ok())
        .flatten();
    let mut filters = Vec::new();
    if !exts_val.is_null()
        && let Ok((_cls, arr)) = exts_val.as_class_vec_ref()
    {
        let exts: Vec<String> = arr
            .iter()
            .filter_map(|v| (!v.is_null()).then(|| v.as_string().ok()).flatten())
            .collect();
        if !exts.is_empty() {
            filters.push(("Allowed Files".to_string(), exts));
        }
    }
    let req = FileDialogRequest {
        title: "Save File".to_string(),
        mode: FileDialogMode::Save,
        directory,
        default_file,
        filters,
        parent: None,
    };
    let Ok(Some(files)) = backend.show_file_dialog(req) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(first) = files.first() else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(path) = &first.path else {
        return Ok(Some(Value::Object(None)));
    };
    if let Some(policy) = vm.sandbox_policy() {
        policy.allow_write_path(path);
    }
    Ok(Some(path.as_str().to_object(&thread).await?))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceCreate(Ljava/lang/String;J)J",
    Any
)]
pub fn persistence_create<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max_size = parameters.pop_long()?.max(0);
    let url_val = parameters.pop()?;
    if url_val.is_null() {
        return Ok(Some(Value::Long(-1)));
    }
    let url = url_val.as_string()?;
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let granted = usize::try_from(max_size)
        .unwrap_or(1024 * 1024)
        .min(16 * 1024 * 1024);
    state.entries.write().entry(url).or_insert(MuffinEntry {
        data: Vec::new(),
        max_size: granted,
        tag: 0,
    });
    Ok(Some(Value::Long(i64::try_from(granted).unwrap_or(0))))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceRead(Ljava/lang/String;)[B",
    Any
)]
pub async fn persistence_read<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let url_val = parameters.pop()?;
    if url_val.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let url = url_val.as_string()?;
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let bytes = state.entries.read().get(&url).map(|e| e.data.clone());
    let Some(raw) = bytes else {
        return Ok(Some(Value::Object(None)));
    };
    let signed: Vec<i8> = raw.into_iter().map(u8::cast_signed).collect();
    let arr = Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed)).await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceWrite(Ljava/lang/String;[B)Z",
    Any
)]
pub fn persistence_write<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data_val = parameters.pop()?;
    let url_val = parameters.pop()?;
    if url_val.is_null() || data_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let url = url_val.as_string()?;
    let raw: Vec<u8> = data_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let mut entries = state.entries.write();
    let entry = entries.entry(url).or_insert_with(|| MuffinEntry {
        data: Vec::new(),
        max_size: raw.len().max(65_536),
        tag: 0,
    });
    let cap = entry.max_size.max(raw.len());
    entry.data = raw.into_iter().take(cap).collect();
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceDelete(Ljava/lang/String;)Z",
    Any
)]
pub fn persistence_delete<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let url_val = parameters.pop()?;
    if url_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let url = url_val.as_string()?;
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let removed = state.entries.write().remove(&url).is_some();
    Ok(Some(Value::from(removed)))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceList(Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn persistence_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let url_val = parameters.pop()?;
    let prefix = if url_val.is_null() {
        String::new()
    } else {
        url_val.as_string()?
    };
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let matching: Vec<String> = state
        .entries
        .read()
        .keys()
        .filter(|k| k.starts_with(&prefix))
        .map(|k| {
            k.strip_prefix(&prefix)
                .unwrap_or(k)
                .trim_start_matches('/')
                .to_string()
        })
        .collect();
    let mut vals = Vec::with_capacity(matching.len());
    for name in &matching {
        vals.push(name.as_str().to_object(&thread).await?);
    }
    let str_arr = vm.class("[Ljava/lang/String;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((str_arr, vals))?,
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceGetTag(Ljava/lang/String;)I",
    Any
)]
pub fn persistence_get_tag<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let url_val = parameters.pop()?;
    if url_val.is_null() {
        return Ok(Some(Value::Int(0)));
    }
    let url = url_val.as_string()?;
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let tag = state.entries.read().get(&url).map_or(0, |e| e.tag);
    Ok(Some(Value::Int(tag)))
}

#[intrinsic_method(
    "org/ristretto/jnlp/RistrettoJnlpBridge.persistenceSetTag(Ljava/lang/String;I)Z",
    Any
)]
pub fn persistence_set_tag<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop_int()?;
    let url_val = parameters.pop()?;
    if url_val.is_null() {
        return Ok(Some(Value::from(false)));
    }
    let url = url_val.as_string()?;
    let vm = thread.vm()?;
    let state = JnlpPersistenceState::for_vm(vm.as_ref())?;
    let updated = if let Some(entry) = state.entries.write().get_mut(&url) {
        entry.tag = tag;
        true
    } else {
        false
    };
    Ok(Some(Value::from(updated)))
}
