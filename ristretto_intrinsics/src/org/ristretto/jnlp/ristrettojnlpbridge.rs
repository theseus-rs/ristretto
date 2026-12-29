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

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::VerifyMode;
    use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION};
    use ristretto_gc::GarbageCollector;
    use ristretto_types::{
        ClipboardData, CursorKind, DisplayBackend, DisplayEvent, HeadlessDisplayBackend, Modifiers,
        Rect, SandboxPolicy, ScreenInfo, SelectedFile, WindowConfig, WindowGeometry, WindowId,
        WindowState,
    };
    use ristretto_vm::{ConfigurationBuilder, Thread as VmThread, VM as ConcreteVm};
    use std::any::Any;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU8, Ordering};

    #[derive(Debug)]
    struct MockJnlpBackend {
        dialog_mode: AtomicU8,
    }

    #[expect(clippy::renamed_function_params)]
    impl DisplayBackend for MockJnlpBackend {
        fn is_headful(&self) -> bool {
            false
        }
        fn screens(&self) -> Vec<ScreenInfo> {
            HeadlessDisplayBackend.screens()
        }
        fn create_window(&self, c: WindowConfig) -> Result<WindowId> {
            HeadlessDisplayBackend.create_window(c)
        }
        fn destroy_window(&self, w: WindowId) -> Result<()> {
            HeadlessDisplayBackend.destroy_window(w)
        }
        fn set_visible(&self, w: WindowId, v: bool) -> Result<()> {
            HeadlessDisplayBackend.set_visible(w, v)
        }
        fn set_bounds(&self, w: WindowId, x: i32, y: i32, wi: u32, h: u32) -> Result<()> {
            HeadlessDisplayBackend.set_bounds(w, x, y, wi, h)
        }
        fn geometry(&self, w: WindowId) -> Option<WindowGeometry> {
            HeadlessDisplayBackend.geometry(w)
        }
        fn set_title(&self, w: WindowId, t: &str) -> Result<()> {
            HeadlessDisplayBackend.set_title(w, t)
        }
        fn set_resizable(&self, w: WindowId, r: bool) -> Result<()> {
            HeadlessDisplayBackend.set_resizable(w, r)
        }
        fn set_decorated(&self, w: WindowId, d: bool) -> Result<()> {
            HeadlessDisplayBackend.set_decorated(w, d)
        }
        fn set_always_on_top(&self, w: WindowId, a: bool) -> Result<()> {
            HeadlessDisplayBackend.set_always_on_top(w, a)
        }
        fn set_state(&self, w: WindowId, s: WindowState) -> Result<()> {
            HeadlessDisplayBackend.set_state(w, s)
        }
        fn state(&self, w: WindowId) -> WindowState {
            HeadlessDisplayBackend.state(w)
        }
        fn set_min_max_size(
            &self,
            w: WindowId,
            min: Option<(u32, u32)>,
            max: Option<(u32, u32)>,
        ) -> Result<()> {
            HeadlessDisplayBackend.set_min_max_size(w, min, max)
        }
        fn set_icon(&self, w: WindowId, wi: u32, h: u32, r: &[u8]) -> Result<()> {
            HeadlessDisplayBackend.set_icon(w, wi, h, r)
        }
        fn set_cursor(&self, w: WindowId, c: CursorKind) -> Result<()> {
            HeadlessDisplayBackend.set_cursor(w, c)
        }
        fn set_opacity(&self, w: WindowId, o: f32) -> Result<()> {
            HeadlessDisplayBackend.set_opacity(w, o)
        }
        fn focus_window(&self, w: WindowId) -> Result<()> {
            HeadlessDisplayBackend.focus_window(w)
        }
        fn to_front(&self, w: WindowId) -> Result<()> {
            HeadlessDisplayBackend.to_front(w)
        }
        fn to_back(&self, w: WindowId) -> Result<()> {
            HeadlessDisplayBackend.to_back(w)
        }
        fn focused_window(&self) -> Option<WindowId> {
            None
        }
        fn window_list(&self) -> Vec<WindowId> {
            Vec::new()
        }
        fn with_surface_mut(&self, _w: WindowId, _f: &mut dyn FnMut(&mut [u32], u32, u32)) -> bool {
            false
        }
        fn with_surface(&self, _w: WindowId, _f: &mut dyn FnMut(&[u32], u32, u32)) -> bool {
            false
        }
        fn mark_dirty(&self, _w: WindowId, _r: Option<Rect>) {}
        fn flush(&self, _w: Option<WindowId>) {}
        fn poll_event(&self) -> Option<DisplayEvent> {
            None
        }
        fn wait_event(&self, _t: u64) -> Option<DisplayEvent> {
            None
        }
        fn push_event(&self, _e: DisplayEvent) {}
        fn wakeup(&self) {}
        fn pointer_position(&self) -> (i32, i32) {
            (0, 0)
        }
        fn modifier_state(&self) -> Modifiers {
            Modifiers::empty()
        }
        fn set_pointer_position(&self, x: i32, y: i32) -> Result<()> {
            HeadlessDisplayBackend.set_pointer_position(x, y)
        }
        fn capture_screen(&self, r: Rect) -> Result<Vec<u32>> {
            HeadlessDisplayBackend.capture_screen(r)
        }
        fn beep(&self) {}
        fn clipboard_get(&self) -> Option<ClipboardData> {
            None
        }
        fn clipboard_set(&self, d: ClipboardData) -> Result<()> {
            HeadlessDisplayBackend.clipboard_set(d)
        }
        fn show_file_dialog(&self, _r: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
            match self.dialog_mode.load(Ordering::Relaxed) {
                0 => Ok(Some(vec![SelectedFile {
                    name: "doc.txt".to_string(),
                    path: Some("/tmp/ristretto_jnlp_doc.txt".to_string()),
                    bytes: None,
                }])),
                1 => Ok(Some(Vec::new())),
                2 => Ok(Some(vec![SelectedFile {
                    name: "mem".to_string(),
                    path: None,
                    bytes: Some(vec![1]),
                }])),
                _ => Ok(None),
            }
        }
        fn desktop_action(&self, _action: DesktopAction) -> Result<bool> {
            Ok(true)
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    async fn thread_with_backend(
        backend: Arc<dyn DisplayBackend>,
    ) -> Result<(Arc<ConcreteVm>, Arc<VmThread>)> {
        let classes_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("classes");
        let gc = GarbageCollector::with_config(
            ristretto_gc::ConfigurationBuilder::new().threads(1).build(),
        );
        let config = ConfigurationBuilder::new()
            .class_path(ClassPath::from(&[classes_path]))
            .java_version(DEFAULT_JAVA_VERSION)
            .add_system_property("java.awt.headless", "true")
            .verify_mode(VerifyMode::None)
            .garbage_collector(gc)
            .batch_compilation(false)
            .display_backend(backend)
            .sandbox_policy(Arc::new(SandboxPolicy::sandboxed(None, None)))
            .build()?;
        let vm = ConcreteVm::new(config).await?;
        let thread = VM::thread_handles(vm.as_ref())
            .get(&1)
            .await
            .expect("primordial thread")
            .thread
            .clone();
        Ok((vm, thread))
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_jnlp_bridge_dialogs_desktop_and_persistence() -> Result<()> {
        // Without display backend
        let (_vm0, thread0) = crate::test::thread().await?;
        assert_eq!(
            show_document(thread0.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::from(false))
        );
        let url0 = "https://example.org".to_object(&thread0).await?;
        assert_eq!(
            show_document(thread0.clone(), Parameters::new(vec![url0]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            show_open_file_dialog(
                thread0.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::from(false),
                ]),
            )
            .await?,
            Some(Value::Object(None))
        );
        assert_eq!(
            show_save_file_dialog(
                thread0,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )
            .await?,
            Some(Value::Object(None))
        );

        // With mock backend + sandbox policy
        let backend = Arc::new(MockJnlpBackend {
            dialog_mode: AtomicU8::new(0),
        });
        let (vm, thread) = thread_with_backend(backend.clone()).await?;

        let url = "https://example.org".to_object(&thread).await?;
        assert_eq!(
            show_document(thread.clone(), Parameters::new(vec![url]))?,
            Some(Value::from(true))
        );

        let hint = "/tmp".to_object(&thread).await?;
        let ext = "txt".to_object(&thread).await?;
        let name = "out.txt".to_object(&thread).await?;
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let exts = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls, vec![ext, Value::Object(None)]))?,
        )
        .await?;

        // Open dialog: single, multi, and cancelled (None)
        let opened = show_open_file_dialog(
            thread.clone(),
            Parameters::new(vec![hint.clone(), exts.clone(), Value::from(false)]),
        )
        .await?
        .expect("opened");
        assert!(!opened.is_null());
        let opened_multi = show_open_file_dialog(
            thread.clone(),
            Parameters::new(vec![hint.clone(), exts.clone(), Value::from(true)]),
        )
        .await?
        .expect("multi");
        assert!(!opened_multi.is_null());
        backend.dialog_mode.store(3, Ordering::Relaxed);
        assert_eq!(
            show_open_file_dialog(
                thread.clone(),
                Parameters::new(vec![hint.clone(), exts.clone(), Value::from(false)]),
            )
            .await?,
            Some(Value::Object(None))
        );

        // Save dialog: success, empty list, path=None, cancelled
        backend.dialog_mode.store(0, Ordering::Relaxed);
        let saved = show_save_file_dialog(
            thread.clone(),
            Parameters::new(vec![hint.clone(), exts.clone(), name.clone()]),
        )
        .await?
        .expect("saved");
        assert_eq!(saved.as_string()?, "/tmp/ristretto_jnlp_doc.txt");
        for mode in [1u8, 2, 3] {
            backend.dialog_mode.store(mode, Ordering::Relaxed);
            assert_eq!(
                show_save_file_dialog(
                    thread.clone(),
                    Parameters::new(vec![hint.clone(), exts.clone(), name.clone()]),
                )
                .await?,
                Some(Value::Object(None))
            );
        }

        // Persistence (muffins): null args, create, write, read, list, tag, delete
        assert_eq!(
            persistence_create(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Long(1024)]),
            )?,
            Some(Value::Long(-1))
        );
        assert_eq!(
            persistence_read(thread.clone(), Parameters::new(vec![Value::Object(None)])).await?,
            Some(Value::Object(None))
        );
        assert_eq!(
            persistence_write(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            persistence_delete(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            persistence_get_tag(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Int(0))
        );
        assert_eq!(
            persistence_set_tag(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Int(1)]),
            )?,
            Some(Value::from(false))
        );

        let base = "https://app.example/muffins".to_object(&thread).await?;
        let key = "https://app.example/muffins/prefs"
            .to_object(&thread)
            .await?;
        assert_eq!(
            persistence_read(thread.clone(), Parameters::new(vec![key.clone()])).await?,
            Some(Value::Object(None))
        );
        assert_eq!(
            persistence_set_tag(
                thread.clone(),
                Parameters::new(vec![key.clone(), Value::Int(2)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            persistence_create(
                thread.clone(),
                Parameters::new(vec![key.clone(), Value::Long(4096)]),
            )?,
            Some(Value::Long(4096))
        );
        let payload = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![10i8, 20, 30]),
        )
        .await?;
        assert_eq!(
            persistence_write(thread.clone(), Parameters::new(vec![key.clone(), payload]),)?,
            Some(Value::from(true))
        );
        let read_back = persistence_read(thread.clone(), Parameters::new(vec![key.clone()]))
            .await?
            .expect("read");
        assert_eq!(&*read_back.as_byte_vec_ref()?, &[10i8, 20, 30]);

        assert_eq!(
            persistence_set_tag(
                thread.clone(),
                Parameters::new(vec![key.clone(), Value::Int(2)]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            persistence_get_tag(thread.clone(), Parameters::new(vec![key.clone()]))?,
            Some(Value::Int(2))
        );

        let listed = persistence_list(thread.clone(), Parameters::new(vec![base]))
            .await?
            .expect("list");
        assert_eq!(listed.as_class_vec_ref()?.1.len(), 1);
        let listed_all =
            persistence_list(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await?
                .expect("list all");
        assert_ne!(listed_all.as_class_vec_ref()?.1, [] as [Value; 0]);

        assert_eq!(
            persistence_delete(thread.clone(), Parameters::new(vec![key.clone()]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            persistence_delete(thread.clone(), Parameters::new(vec![key]))?,
            Some(Value::from(false))
        );

        // Write to a brand-new key without prior persistence_create (covers or_insert_with)
        let fresh_key = "https://app.example/muffins/fresh"
            .to_object(&thread)
            .await?;
        let fresh_payload =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![1i8, 2]))
                .await?;
        assert_eq!(
            persistence_write(
                thread.clone(),
                Parameters::new(vec![fresh_key.clone(), fresh_payload]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            persistence_delete(thread.clone(), Parameters::new(vec![fresh_key]))?,
            Some(Value::from(true))
        );

        // Empty exts array covers !exts.is_empty() false branch in open & save dialogs
        let str_arr_cls = thread.class("[Ljava/lang/String;").await?;
        let empty_exts = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((str_arr_cls, vec![Value::Object(None)]))?,
        )
        .await?;
        backend.dialog_mode.store(0, Ordering::Relaxed);
        let _ = show_open_file_dialog(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                empty_exts.clone(),
                Value::from(false),
            ]),
        )
        .await?;
        let _ = show_save_file_dialog(
            thread,
            Parameters::new(vec![Value::Object(None), empty_exts, Value::Object(None)]),
        )
        .await?;

        // Exercise all forwarding DisplayBackend methods on MockJnlpBackend
        let wid = WindowId::new(1);
        assert!(!backend.is_headful());
        let _ = backend.screens();
        let _ = backend.create_window(WindowConfig::default());
        let _ = backend.destroy_window(wid);
        let _ = backend.set_visible(wid, true);
        let _ = backend.set_bounds(wid, 0, 0, 10, 10);
        let _ = backend.geometry(wid);
        let _ = backend.set_title(wid, "t");
        let _ = backend.set_resizable(wid, true);
        let _ = backend.set_decorated(wid, true);
        let _ = backend.set_always_on_top(wid, false);
        let _ = backend.set_state(wid, WindowState::Normal);
        let _ = backend.state(wid);
        let _ = backend.set_min_max_size(wid, None, None);
        let _ = backend.set_icon(wid, 1, 1, &[0, 0, 0, 0]);
        let _ = backend.set_cursor(wid, CursorKind::Default);
        let _ = backend.set_opacity(wid, 1.0);
        let _ = backend.focus_window(wid);
        let _ = backend.to_front(wid);
        let _ = backend.to_back(wid);
        assert!(backend.focused_window().is_none());
        assert_eq!(backend.window_list(), Vec::new());
        assert!(!backend.with_surface_mut(wid, &mut |_, _, _| {}));
        assert!(!backend.with_surface(wid, &mut |_, _, _| {}));
        backend.mark_dirty(wid, None);
        backend.flush(None);
        assert!(backend.poll_event().is_none());
        assert!(backend.wait_event(0).is_none());
        backend.push_event(DisplayEvent::Wakeup);
        backend.wakeup();
        assert_eq!(backend.pointer_position(), (0, 0));
        assert_eq!(backend.modifier_state(), Modifiers::empty());
        let _ = backend.set_pointer_position(0, 0);
        let _ = backend.capture_screen(Rect::default());
        backend.beep();
        assert!(backend.clipboard_get().is_none());
        let _ = backend.clipboard_set(ClipboardData::Text("x".to_string()));
        assert!(backend.as_any().is::<MockJnlpBackend>());
        Ok(())
    }
}
