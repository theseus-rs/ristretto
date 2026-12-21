//! Interactive browser GUI / Applet / JNLP session driver backed by [`HostBridgeDisplayBackend`].

use crate::RuntimePaths;
use ristretto_appletviewer::{AppletLaunchOptions, AppletViewer};
use ristretto_classloader::{ClassPath, ClassPathEntry, Memory};
use ristretto_compiler::{
    ClassPathIndex, Compiler as RistrettoCompiler, CompilerOptions, SourceUnit, SourceVersion,
    TargetVersion,
};
#[cfg(any(test, target_family = "wasm"))]
use ristretto_gui::HostRequest;
use ristretto_gui::{AudioChunk, HostBridgeDisplayBackend, WindowFrameUpdate};
use ristretto_javaws::{JavaWebStart, JavaWsLaunchOptions};
use ristretto_types::{
    ClipboardData, DisplayBackend, DisplayEvent, Modifiers, MouseButton, SandboxPolicy,
    SelectedFile, WindowId,
};
use ristretto_vm::{ConfigurationBuilder, VM};
use serde::Deserialize;
#[cfg(any(test, target_family = "wasm"))]
use serde::Serialize;
use std::cell::RefCell;
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Mutex as AsyncMutex;

const GUI_CONSOLE_LIMIT: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuiStartRequest {
    pub java_version: u16,
    /// `"swing"`, `"awt"`, `"applet"`, `"jnlp"`, or `"jar"`.
    pub kind: String,
    #[serde(default)]
    pub main_class: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub entry_file: Option<String>,
    #[serde(default = "default_vp_width")]
    pub viewport_width: u32,
    #[serde(default = "default_vp_height")]
    pub viewport_height: u32,
    #[serde(default)]
    pub allow_remote_fetch: bool,
    #[serde(default)]
    pub trust_all: bool,
}

const fn default_vp_width() -> u32 {
    1024
}

const fn default_vp_height() -> u32 {
    680
}

#[derive(Debug, Default)]
struct SharedConsole {
    lines: Mutex<Vec<(String, String)>>,
    total_bytes: Mutex<usize>,
}

impl SharedConsole {
    fn push(&self, stream: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        let Ok(mut total) = self.total_bytes.lock() else {
            return;
        };
        if *total >= GUI_CONSOLE_LIMIT {
            return;
        }
        *total = total.saturating_add(text.len());
        if let Ok(mut lines) = self.lines.lock() {
            lines.push((stream.to_string(), text.to_string()));
        }
    }

    fn drain(&self) -> Vec<(String, String)> {
        self.lines
            .lock()
            .map_or_else(|_| Vec::new(), |mut l| l.drain(..).collect())
    }
}

#[derive(Clone, Debug)]
struct GuiWriter {
    stream: &'static str,
    console: Arc<SharedConsole>,
}

impl Write for GuiWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        self.console.push(self.stream, &text);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct GuiSession {
    pub backend: Arc<HostBridgeDisplayBackend>,
    console: Arc<SharedConsole>,
    task: Option<Pin<Box<dyn Future<Output = ()>>>>,
    vm: Arc<Mutex<Option<Weak<VM>>>>,
    finished: bool,
    error: Arc<Mutex<Option<String>>>,
}

impl Drop for GuiSession {
    fn drop(&mut self) {
        // Capture the VM weak ref before dropping `self.task` (which releases `run_until`'s
        // `Rc<LocalSet>` clone), then cancel background tasks to break any `LocalSet -> task ->
        // Arc<VM>` cycle on WASI so the VM and its GC heap are reclaimed immediately.
        let vm = self
            .vm
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .and_then(|weak| weak.upgrade());
        drop(self.task.take());
        if let Some(vm) = vm {
            vm.cancel_background_tasks();
        }
    }
}

struct GuiCompilerCache {
    java_version: u16,
    java_home: PathBuf,
    classpath: Arc<ClassPathIndex>,
}

#[derive(Default)]
struct GuiRuntimeClassCache {
    java_home: PathBuf,
    applet_rt: Option<ClassPathEntry>,
    jnlp_rt: Option<ClassPathEntry>,
}

#[cfg(target_family = "wasm")]
static GUI_SESSION: crate::wasm_state::WasmGlobal<RefCell<Option<GuiSession>>> =
    crate::wasm_state::WasmGlobal::new(RefCell::new(None));
#[cfg(target_family = "wasm")]
static GUI_COMPILER_CACHE: crate::wasm_state::WasmGlobal<RefCell<Option<GuiCompilerCache>>> =
    crate::wasm_state::WasmGlobal::new(RefCell::new(None));
#[cfg(target_family = "wasm")]
static GUI_RUNTIME_CLASSES: crate::wasm_state::WasmGlobal<RefCell<GuiRuntimeClassCache>> =
    crate::wasm_state::WasmGlobal::new(RefCell::new(GuiRuntimeClassCache {
        java_home: PathBuf::new(),
        applet_rt: None,
        jnlp_rt: None,
    }));

#[cfg(not(target_family = "wasm"))]
thread_local! {
    static GUI_SESSION: RefCell<Option<GuiSession>> = const { RefCell::new(None) };
    static GUI_COMPILER_CACHE: RefCell<Option<GuiCompilerCache>> = const { RefCell::new(None) };
    static GUI_RUNTIME_CLASSES: RefCell<GuiRuntimeClassCache> = RefCell::new(GuiRuntimeClassCache::default());
}

/// Writes a staged file under `/workspace/<path>` (creating intermediate directories safely).
pub(crate) fn stage_file(rel_path: &str, data: &[u8]) -> Result<(), String> {
    let paths = RuntimePaths::default();
    let cleaned = rel_path.trim_start_matches('/');
    if cleaned.is_empty() || cleaned.contains("..") {
        return Err(format!("invalid workspace path: {rel_path}"));
    }
    let dest = paths.workspace.join(cleaned);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&dest, data).map_err(|e| e.to_string())?;
    Ok(())
}

/// Initializes a new persistent GUI session driven cooperatively by `poll_gui`.
pub(crate) fn start_gui(request_json: &str) -> Result<(), String> {
    let req: GuiStartRequest =
        serde_json::from_str(request_json).map_err(|e| format!("invalid gui request: {e}"))?;

    let backend = Arc::new(HostBridgeDisplayBackend::new(
        req.viewport_width.max(320),
        req.viewport_height.max(240),
    ));
    #[cfg(any(test, target_family = "wasm"))]
    backend
        .virtual_backend()
        .set_flush_callback(Arc::new(|_| crate::host_turn::wake_driver()));
    let console = Arc::new(SharedConsole::default());
    let error_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let vm_slot: Arc<Mutex<Option<Weak<VM>>>> = Arc::new(Mutex::new(None));
    let backend_clone = Arc::clone(&backend);
    let console_clone = Arc::clone(&console);
    let error_clone = Arc::clone(&error_slot);
    let vm_clone = Arc::clone(&vm_slot);

    let future: Pin<Box<dyn Future<Output = ()>>> = Box::pin(async move {
        if let Err(err) = run_gui_session(req, backend_clone, console_clone.clone(), vm_clone).await
        {
            console_clone.push("stderr", &format!("GUI session error: {err}\n"));
            if let Ok(mut guard) = error_clone.lock() {
                *guard = Some(err);
            }
        }
    });

    GUI_SESSION.with(|slot| {
        *slot.borrow_mut() = Some(GuiSession {
            backend,
            console,
            task: Some(future),
            vm: vm_slot,
            finished: false,
            error: error_slot,
        });
    });
    Ok(())
}

#[cfg(any(test, target_family = "wasm"))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JSON wire payload mirrors independent AWT window state flags"
)]
struct PollWindow {
    id: u64,
    title: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    visible: bool,
    decorated: bool,
    resizable: bool,
    always_on_top: bool,
    kind: String,
    focused: bool,
    cursor: String,
    z_index: usize,
}

#[cfg(any(test, target_family = "wasm"))]
#[derive(Serialize)]
struct PollConsole {
    stream: String,
    text: String,
}

#[cfg(any(test, target_family = "wasm"))]
#[derive(Serialize)]
#[serde(tag = "type")]
enum PollHostRequest {
    OpenUrl {
        url: String,
    },
    DownloadFile {
        filename: String,
        bytes: Vec<u8>,
    },
    SetClipboardText {
        text: String,
    },
    Beep,
    Notify {
        caption: String,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    JsEval {
        request_id: u64,
        script: String,
    },
}

#[cfg(any(test, target_family = "wasm"))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "JSON wire payload carries independent session lifecycle and media dirty flags"
)]
struct PollSnapshot {
    running: bool,
    busy: bool,
    error: Option<String>,
    has_frames: bool,
    has_audio: bool,
    windows: Vec<PollWindow>,
    console: Vec<PollConsole>,
    host_requests: Vec<PollHostRequest>,
}

/// Cooperatively advances the active GUI session on `runtime` and returns JSON state snapshot.
#[cfg(any(test, target_family = "wasm"))]
pub(crate) fn poll_gui(runtime: &tokio::runtime::Runtime) -> String {
    GUI_SESSION.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return r#"{"running":false,"error":"GUI session busy"}"#.to_owned();
        };
        let Some(session) = guard.as_mut() else {
            return r#"{"running":false,"windows":[],"console":[],"hostRequests":[]}"#.to_owned();
        };

        let mut busy = false;
        if let Some(task) = &mut session.task {
            let turn_budget = std::time::Duration::from_millis(45);
            let backend = &session.backend;
            let (poll, was_idle) = crate::host_turn::drive_for_status_until(
                runtime,
                task.as_mut(),
                turn_budget,
                || backend.has_dirty_frames(),
            );
            busy = !was_idle;
            if poll.is_ready() {
                session.task = None;
                session.finished = true;
                busy = false;
            }
        }

        let windows: Vec<PollWindow> = session
            .backend
            .window_snapshots()
            .into_iter()
            .map(|w| PollWindow {
                id: w.id.0,
                title: w.title,
                x: w.x,
                y: w.y,
                width: w.width,
                height: w.height,
                visible: w.visible,
                decorated: w.decorated,
                resizable: w.resizable,
                always_on_top: w.always_on_top,
                kind: format!("{:?}", w.kind),
                focused: w.focused,
                cursor: format!("{:?}", w.cursor),
                z_index: w.z_index,
            })
            .collect();

        let console: Vec<PollConsole> = session
            .console
            .drain()
            .into_iter()
            .map(|(stream, text)| PollConsole { stream, text })
            .collect();

        let host_requests: Vec<PollHostRequest> = session
            .backend
            .take_host_requests()
            .into_iter()
            .map(|r| match r {
                HostRequest::OpenUrl { url } => PollHostRequest::OpenUrl { url },
                HostRequest::DownloadFile { filename, bytes } => {
                    PollHostRequest::DownloadFile { filename, bytes }
                }
                HostRequest::SetClipboardText { text } => {
                    PollHostRequest::SetClipboardText { text }
                }
                HostRequest::Beep => PollHostRequest::Beep,
                HostRequest::Notify { caption, text } => PollHostRequest::Notify { caption, text },
                HostRequest::JsEval { request_id, script } => {
                    PollHostRequest::JsEval { request_id, script }
                }
            })
            .collect();

        let snapshot = PollSnapshot {
            running: !session.finished,
            busy,
            error: session.error.lock().ok().and_then(|g| g.clone()),
            has_frames: session.backend.has_dirty_frames(),
            has_audio: session.backend.has_pending_audio(),
            windows,
            console,
            host_requests,
        };
        serde_json::to_string(&snapshot)
            .unwrap_or_else(|_| r#"{"running":false,"error":"serialize failed"}"#.to_owned())
    })
}

/// Drains dirty RGBA8 window frames from the active GUI session.
pub(crate) fn take_frames() -> Vec<WindowFrameUpdate> {
    GUI_SESSION.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or_else(Vec::new, |s| s.backend.take_dirty_frames())
    })
}

/// Drains queued audio chunks from the active GUI session.
pub(crate) fn take_audio() -> Vec<AudioChunk> {
    GUI_SESSION.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or_else(Vec::new, |s| s.backend.take_audio_chunks())
    })
}

/// Stops and drops the active GUI session and cleans `/workspace` for the next launch.
pub(crate) fn stop_gui() {
    GUI_SESSION.with(|slot| {
        *slot.borrow_mut() = None;
    });
    let paths = RuntimePaths::default();
    if let Ok(entries) = std::fs::read_dir(&paths.workspace) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// Pushes a JSON-encoded host input event into the active GUI backend.
#[expect(clippy::too_many_lines)]
pub(crate) fn push_event_json(event_json: &str) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(event_json) else {
        return;
    };
    let Some(ty) = val.get("type").and_then(serde_json::Value::as_str) else {
        return;
    };
    let wid = WindowId(
        val.get("window")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0),
    );
    let modifiers = Modifiers::from_bits_truncate(
        u32::try_from(
            val.get("modifiers")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        )
        .unwrap_or(0),
    );
    let ts = val
        .get("timestampMs")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    let field_signed = |k: &str| {
        i32::try_from(val.get(k).and_then(serde_json::Value::as_i64).unwrap_or(0)).unwrap_or(0)
    };
    let field_unsigned = |k: &str| {
        u32::try_from(val.get(k).and_then(serde_json::Value::as_u64).unwrap_or(0)).unwrap_or(0)
    };
    let button = match val.get("button").and_then(serde_json::Value::as_str) {
        Some("Middle") => MouseButton::Middle,
        Some("Right") => MouseButton::Right,
        _ => MouseButton::Left,
    };

    GUI_SESSION.with(|slot| {
        let guard = slot.borrow();
        let Some(session) = guard.as_ref() else {
            return;
        };
        let backend = &session.backend;
        match ty {
            "ViewportResized" => {
                backend.set_viewport(field_unsigned("width"), field_unsigned("height"), 1.0);
            }
            "SetClipboardText" => {
                if let Some(text) = val.get("text").and_then(serde_json::Value::as_str) {
                    let _ = backend.clipboard_set(ClipboardData::Text(text.to_string()));
                }
            }
            "StageSelectedFiles" => {
                if let Some(arr) = val.get("files").and_then(serde_json::Value::as_array) {
                    let selected: Vec<SelectedFile> = arr
                        .iter()
                        .filter_map(|f| {
                            let name = f.get("name")?.as_str()?.to_string();
                            let path = f
                                .get("path")
                                .and_then(serde_json::Value::as_str)
                                .map(ToString::to_string);
                            Some(SelectedFile {
                                name,
                                path,
                                bytes: None,
                            })
                        })
                        .collect();
                    backend.stage_selected_files(selected);
                }
            }
            "WindowFocused" => {
                let focused = val
                    .get("focused")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);
                backend.push_event(DisplayEvent::WindowFocused {
                    window: wid,
                    focused,
                });
            }
            "WindowMoved" => {
                backend.virtual_backend().notify_host_move(
                    wid,
                    field_signed("x"),
                    field_signed("y"),
                );
            }
            "WindowResized" => {
                backend.virtual_backend().notify_host_resize(
                    wid,
                    field_unsigned("width").max(1),
                    field_unsigned("height").max(1),
                    1.0,
                );
            }
            "WindowCloseRequested" => {
                backend.push_event(DisplayEvent::WindowCloseRequested { window: wid });
            }
            "MouseMoved" => {
                backend.push_event(DisplayEvent::MouseMoved {
                    window: wid,
                    x: field_signed("x"),
                    y: field_signed("y"),
                    screen_x: field_signed("screenX"),
                    screen_y: field_signed("screenY"),
                    modifiers,
                    timestamp_ms: ts,
                });
            }
            "MouseEntered" => {
                backend.push_event(DisplayEvent::MouseEntered {
                    window: wid,
                    x: field_signed("x"),
                    y: field_signed("y"),
                    screen_x: field_signed("screenX"),
                    screen_y: field_signed("screenY"),
                    modifiers,
                    timestamp_ms: ts,
                });
            }
            "MouseExited" => {
                backend.push_event(DisplayEvent::MouseExited {
                    window: wid,
                    x: field_signed("x"),
                    y: field_signed("y"),
                    screen_x: field_signed("screenX"),
                    screen_y: field_signed("screenY"),
                    modifiers,
                    timestamp_ms: ts,
                });
            }
            "MousePressed" => {
                backend.push_event(DisplayEvent::MousePressed {
                    window: wid,
                    button,
                    x: field_signed("x"),
                    y: field_signed("y"),
                    screen_x: field_signed("screenX"),
                    screen_y: field_signed("screenY"),
                    click_count: field_unsigned("clickCount").max(1),
                    modifiers,
                    timestamp_ms: ts,
                });
            }
            "MouseReleased" => {
                backend.push_event(DisplayEvent::MouseReleased {
                    window: wid,
                    button,
                    x: field_signed("x"),
                    y: field_signed("y"),
                    screen_x: field_signed("screenX"),
                    screen_y: field_signed("screenY"),
                    click_count: field_unsigned("clickCount").max(1),
                    modifiers,
                    timestamp_ms: ts,
                });
            }
            "MouseWheel" => {
                let dx = val
                    .get("deltaX")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                let dy = val
                    .get("deltaY")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(0.0);
                backend.push_event(DisplayEvent::MouseWheel {
                    window: wid,
                    x: field_signed("x"),
                    y: field_signed("y"),
                    screen_x: field_signed("screenX"),
                    screen_y: field_signed("screenY"),
                    delta_x: dx,
                    delta_y: dy,
                    modifiers,
                    timestamp_ms: ts,
                });
            }
            "KeyPressed" | "KeyReleased" => {
                let key_char = val
                    .get("keyChar")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|s| s.chars().next());
                let key_code = field_signed("keyCode");
                let key_location = val
                    .get("keyLocation")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .unwrap_or(1);
                let raw_code = field_unsigned("rawCode");
                let ev = if ty == "KeyPressed" {
                    DisplayEvent::KeyPressed {
                        window: wid,
                        key_code,
                        key_location,
                        raw_code,
                        key_char,
                        modifiers,
                        timestamp_ms: ts,
                    }
                } else {
                    DisplayEvent::KeyReleased {
                        window: wid,
                        key_code,
                        key_location,
                        raw_code,
                        key_char,
                        modifiers,
                        timestamp_ms: ts,
                    }
                };
                backend.push_event(ev);
            }
            _ => {}
        }
    });
}

async fn run_gui_session(
    req: GuiStartRequest,
    backend: Arc<HostBridgeDisplayBackend>,
    console: Arc<SharedConsole>,
    vm_slot: Arc<Mutex<Option<Weak<VM>>>>,
) -> Result<(), String> {
    run_gui_session_with_paths(req, RuntimePaths::default(), backend, console, vm_slot).await
}

fn record_session_vm(vm_slot: &Arc<Mutex<Option<Weak<VM>>>>, vm: &Arc<VM>) {
    if let Ok(mut guard) = vm_slot.lock() {
        *guard = Some(Arc::downgrade(vm));
    }
}

#[expect(clippy::too_many_lines)]
async fn run_gui_session_with_paths(
    req: GuiStartRequest,
    paths: RuntimePaths,
    backend: Arc<HostBridgeDisplayBackend>,
    console: Arc<SharedConsole>,
    vm_slot: Arc<Mutex<Option<Weak<VM>>>>,
) -> Result<(), String> {
    let workspace = &paths.workspace;
    let java_home = &paths.java_home;

    // Collect all staged .java and .jar files in /workspace
    let mut java_files = Vec::new();
    let mut jar_files = Vec::new();
    collect_workspace_files(workspace, &mut java_files, &mut jar_files);

    // Pre-compile any staged .java files in memory (alongside applet/jnlp APIs if needed)
    let mut mem_entries: Vec<ClassPathEntry> = Vec::new();
    let mut extra_compile_cp: Vec<PathBuf> = jar_files.clone();

    if req.kind == "applet" {
        let applet_rt = cached_applet_runtime_classes(java_home).await?;
        // Write runtime classes to a temp dir so ristretto_compiler can resolve JSObject if user applet imports it
        if let ClassPathEntry::Memory(mem) = &applet_rt {
            let rt_dir = paths.workspace.join(".ristretto-applet-rt");
            write_memory_classes_to_dir(mem, &rt_dir).await;
            extra_compile_cp.push(rt_dir);
        }
        mem_entries.push(applet_rt);
    } else if req.kind == "jnlp" {
        let jnlp_rt = cached_jnlp_runtime_classes(java_home).await?;
        if let ClassPathEntry::Memory(mem) = &jnlp_rt {
            let rt_dir = paths.workspace.join(".ristretto-jnlp-rt");
            write_memory_classes_to_dir(mem, &rt_dir).await;
            extra_compile_cp.push(rt_dir);
        }
        mem_entries.push(jnlp_rt);
    }

    if !java_files.is_empty() {
        console.push(
            "stdout",
            &format!("Compiling {} Java source file(s)...\n", java_files.len()),
        );
        let compiled_mem =
            compile_workspace_java(java_home, req.java_version, &java_files, &extra_compile_cp)
                .await?;
        mem_entries.push(compiled_mem);
        console.push("stdout", "Compilation finished; booting VM...\n");
    }

    let backend_dyn: Arc<dyn DisplayBackend> = backend;

    match req.kind.as_str() {
        "applet" => {
            let html_path = req
                .entry_file
                .as_deref()
                .map(|p| workspace.join(p))
                .or_else(|| find_first_with_ext(workspace, "html"))
                .ok_or_else(|| "No .html file found for applet launch".to_string())?;
            let opts = AppletLaunchOptions {
                java_home: Some(java_home.clone()),
                extra_class_path: jar_files,
                memory_class_path: mem_entries,
                display_backend: Some(backend_dyn),
                no_sandbox: req.trust_all,
                allow_codebase_network: req.allow_remote_fetch,
                exit_on_last_close: false,
                base_dir: Some(workspace.clone()),
                ..AppletLaunchOptions::default()
            };
            let viewer = AppletViewer::launch_html_file(&html_path, opts)
                .await
                .map_err(|e| e.to_string())?;
            record_session_vm(&vm_slot, viewer.vm());
            keep_session_alive(viewer.vm()).await;
        }
        "jnlp" => {
            let jnlp_path = req
                .entry_file
                .as_deref()
                .map(|p| workspace.join(p))
                .or_else(|| find_first_with_ext(workspace, "jnlp"))
                .ok_or_else(|| "No .jnlp file found for Java Web Start launch".to_string())?;
            let opts = JavaWsLaunchOptions {
                java_home: Some(java_home.clone()),
                cache_dir: Some(PathBuf::from("/tmp/javaws-cache")),
                base_dir: Some(workspace.clone()),
                extra_class_path: jar_files,
                memory_class_path: mem_entries,
                display_backend: Some(backend_dyn),
                offline: !req.allow_remote_fetch,
                allow_remote_fetch: req.allow_remote_fetch,
                no_splash: true,
                trust_all: req.trust_all,
                ..JavaWsLaunchOptions::default()
            };
            let session = JavaWebStart::launch_file(&jnlp_path, opts)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(vm) = session.vm() {
                record_session_vm(&vm_slot, vm);
                keep_session_alive(vm).await;
            }
        }
        _ => {
            let mut cp_entries = mem_entries;
            let mut jar_main_class: Option<String> = None;
            for jar in &jar_files {
                let entry = ClassPathEntry::new(jar.as_os_str());
                if jar_main_class.is_none()
                    && req.main_class.is_empty()
                    && let ClassPathEntry::Jar(jar_entry) = &entry
                    && let Ok(manifest) = jar_entry.manifest().await
                    && let Some(mc) = manifest.attribute("Main-Class")
                {
                    let trimmed = mc.trim();
                    if !trimmed.is_empty() {
                        jar_main_class = Some(trimmed.to_string());
                    }
                }
                cp_entries.push(entry);
            }
            cp_entries.push(ClassPathEntry::new(workspace.as_os_str()));

            let main_class = if !req.main_class.is_empty() {
                req.main_class.clone()
            } else if let Some(first_java) = java_files.first() {
                resolve_java_main_class(first_java)
            } else if let Some(mc) = jar_main_class {
                mc
            } else {
                "Main".to_string()
            };

            let stdout_w: Arc<AsyncMutex<dyn Write + Send + Sync>> =
                Arc::new(AsyncMutex::new(GuiWriter {
                    stream: "stdout",
                    console: console.clone(),
                }));
            let stderr_w: Arc<AsyncMutex<dyn Write + Send + Sync>> =
                Arc::new(AsyncMutex::new(GuiWriter {
                    stream: "stderr",
                    console: console.clone(),
                }));

            let mut builder = ConfigurationBuilder::new()
                .java_home(java_home.clone())
                .interpreted(!cfg!(target_family = "wasm"))
                .class_path(ClassPath::new(cp_entries))
                .main_class(main_class)
                .display_backend(backend_dyn)
                .stdout(stdout_w)
                .stderr(stderr_w)
                .add_system_property("user.dir", workspace.to_string_lossy())
                .add_system_property("user.home", "/tmp")
                .add_system_property("java.io.tmpdir", "/tmp")
                .add_system_property("java.security.egd", "file:/dev/urandom")
                .add_system_property("user.language", "en")
                .add_system_property("file.encoding", "UTF-8")
                .add_system_property("java.util.concurrent.ForkJoinPool.common.parallelism", "0");
            #[cfg(target_family = "wasm")]
            {
                builder = builder
                    .max_heap_size(512 * 1024 * 1024)
                    .add_system_property("os.name", "Linux")
                    .wasm_jit_host(crate::component::wasm_jit_host());
            }

            if !req.trust_all {
                let policy = SandboxPolicy::sandboxed(None, None);
                policy.allow_read_path(java_home);
                policy.allow_read_path(workspace);
                policy.allow_read_path("/usr/share/fonts");
                policy.allow_read_path("/tmp");
                policy.allow_read_path("/dev/urandom");
                policy.allow_read_path("/dev/random");
                builder = builder.sandbox_policy(Arc::new(policy));
            }

            let config = builder.build().map_err(|e| e.to_string())?;
            let vm = VM::new(config).await.map_err(|e| e.to_string())?;
            record_session_vm(&vm_slot, &vm);
            let main_args: Vec<&str> = req.args.iter().map(String::as_str).collect();
            if let Err(err) = vm.invoke_main(&main_args).await {
                if let ristretto_vm::Error::Throwable(throwable) = &err {
                    let _ = vm
                        .invoke(
                            "java.lang.Throwable",
                            "printStackTrace()V",
                            std::slice::from_ref(throwable),
                        )
                        .await;
                }
                return Err(err.to_string());
            }
            keep_session_alive(&vm).await;
        }
    }

    Ok(())
}

async fn keep_session_alive(vm: &Arc<VM>) -> ! {
    // Keep polling the VM's LocalScheduler so spawned AWT-XAWT / AWT-EventQueue-0 / Swing Timer
    // and application worker threads execute cooperatively without spurious 16ms sleep timers;
    // `host_turn::drive_for_status` bounds each turn and reports idle vs busy cleanly.
    vm.drive_background_tasks().await
}

async fn cached_applet_runtime_classes(java_home: &Path) -> Result<ClassPathEntry, String> {
    let cached = GUI_RUNTIME_CLASSES.with(|cell| {
        let cache = cell.borrow();
        if cache.java_home == java_home {
            cache.applet_rt.clone()
        } else {
            None
        }
    });
    if let Some(entry) = cached {
        return Ok(entry);
    }
    let entry = ristretto_appletviewer::compile_applet_runtime_classes(java_home)
        .await
        .map_err(|e| e.to_string())?;
    GUI_RUNTIME_CLASSES.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.java_home != java_home {
            cache.java_home = java_home.to_path_buf();
            cache.jnlp_rt = None;
        }
        cache.applet_rt = Some(entry.clone());
    });
    Ok(entry)
}

async fn cached_jnlp_runtime_classes(java_home: &Path) -> Result<ClassPathEntry, String> {
    let cached = GUI_RUNTIME_CLASSES.with(|cell| {
        let cache = cell.borrow();
        if cache.java_home == java_home {
            cache.jnlp_rt.clone()
        } else {
            None
        }
    });
    if let Some(entry) = cached {
        return Ok(entry);
    }
    let entry = ristretto_javaws::compile_jnlp_runtime_classes(java_home)
        .await
        .map_err(|e| e.to_string())?;
    GUI_RUNTIME_CLASSES.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cache.java_home != java_home {
            cache.java_home = java_home.to_path_buf();
            cache.applet_rt = None;
        }
        cache.jnlp_rt = Some(entry.clone());
    });
    Ok(entry)
}

fn extract_java_package(source: &str) -> Option<String> {
    let bytes = source.as_bytes();
    let mut i = 0;
    let mut stripped = String::with_capacity(source.len().min(4096));
    while i < bytes.len() && stripped.len() < 4096 {
        if bytes.get(i..i + 2) == Some(b"/*") {
            i += 2;
            while i + 1 < bytes.len() && bytes.get(i..i + 2) != Some(b"*/") {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            stripped.push(' ');
        } else if bytes.get(i..i + 2) == Some(b"//") {
            i += 2;
            while let Some(&b) = bytes.get(i) {
                if b == b'\n' {
                    break;
                }
                i += 1;
            }
            stripped.push(' ');
        } else if let Some(ch) = source.get(i..).and_then(|s| s.chars().next()) {
            stripped.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    let mut tokens = stripped.split_whitespace();
    while let Some(tok) = tokens.next() {
        if tok == "package" {
            let mut pkg = String::new();
            for next in tokens.by_ref() {
                if let Some(prefix) = next.strip_suffix(';') {
                    pkg.push_str(prefix);
                    break;
                }
                pkg.push_str(next);
            }
            let trimmed = pkg.trim().trim_end_matches(';');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
            return None;
        }
        if matches!(
            tok,
            "import" | "public" | "class" | "interface" | "enum" | "record"
        ) {
            return None;
        }
    }
    None
}

fn resolve_java_main_class(path: &Path) -> String {
    let simple = path
        .file_stem()
        .map_or_else(|| "Main".to_string(), |s| s.to_string_lossy().into_owned());
    if let Ok(src) = std::fs::read_to_string(path)
        && let Some(pkg) = extract_java_package(&src)
    {
        return format!("{pkg}.{simple}");
    }
    simple
}

async fn compile_workspace_java(
    java_home: &Path,
    java_version: u16,
    java_files: &[PathBuf],
    extra_cp: &[PathBuf],
) -> Result<ClassPathEntry, String> {
    let src_ver = match java_version {
        8 => SourceVersion::Java8,
        11 => SourceVersion::Java11,
        17 => SourceVersion::Java17,
        21 => SourceVersion::Java21,
        _ => SourceVersion::Java25,
    };
    let mut base_options = CompilerOptions {
        java_home: Some(java_home.to_path_buf()),
        source_version: src_ver,
        target_version: TargetVersion(src_ver),
        use_default_class_path: false,
        nowarn: true,
        ..CompilerOptions::default()
    };
    base_options.lint.none = true;

    let mut options = base_options.clone();
    options.class_path = extra_cp.to_vec();
    if java_version >= 11
        && (java_home.join("jmods/jdk.jsobject.jmod").exists()
            || java_home.join("legal/jdk.jsobject").exists())
        && !extra_cp.is_empty()
    {
        options
            .patch_modules
            .insert("jdk.jsobject".to_string(), extra_cp.to_vec());
    }

    // Share the immutable JDK ClassPathIndex across GUI launches so switching presets avoids
    // re-indexing the entire JDK jimage/rt.jar every time.
    let cached = GUI_COMPILER_CACHE.with(|cell| cell.borrow_mut().take());
    let cache = match cached {
        Some(cache) if cache.java_version == java_version && cache.java_home == java_home => cache,
        _ => {
            let classpath =
                Arc::new(ClassPathIndex::from_options(&base_options).map_err(|e| e.to_string())?);
            GuiCompilerCache {
                java_version,
                java_home: java_home.to_path_buf(),
                classpath,
            }
        }
    };
    let classpath = cache
        .classpath
        .with_user_classpath(&options)
        .map_err(|e| e.to_string())?;
    GUI_COMPILER_CACHE.with(|cell| *cell.borrow_mut() = Some(cache));
    let compiler = RistrettoCompiler::with_classpath(options, Arc::new(classpath));

    let mut units = Vec::with_capacity(java_files.len());
    for path in java_files {
        let src = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let simple = path
            .file_stem()
            .map_or_else(|| "Main".to_string(), |s| s.to_string_lossy().into_owned());
        let internal_name = match extract_java_package(&src) {
            Some(pkg) => format!("{}/{simple}", pkg.replace('.', "/")),
            None => simple,
        };
        units.push(SourceUnit::from_class_name(&internal_name, src));
    }

    let output = compiler
        .compile_sources(&units)
        .map_err(|e| e.to_string())?;

    let mem = Memory::new("workspace-compiled");
    for (_name, bytes) in output.classes {
        mem.add_class(&bytes).await.map_err(|e| e.to_string())?;
    }
    Ok(ClassPathEntry::Memory(mem))
}

async fn write_memory_classes_to_dir(mem: &Memory, dir: &Path) {
    let Ok(names) = mem.class_names().await else {
        return;
    };
    for name in names {
        if let Ok(bytes) = mem.read_class_bytes(&name).await {
            let path = dir.join(format!("{name}.class"));
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&path, &bytes);
        }
    }
}

fn collect_workspace_files(dir: &Path, java_out: &mut Vec<PathBuf>, jar_out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !entry.file_name().to_string_lossy().starts_with('.') {
                collect_workspace_files(&path, java_out, jar_out);
            }
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("java"))
        {
            java_out.push(path);
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
        {
            jar_out.push(path);
        }
    }
}

fn find_first_with_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ext))
        {
            return Some(path);
        }
    }
    None
}

#[cfg(all(test, not(target_family = "wasm")))]
mod gui_tests {
    use super::*;

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "cooperative GUI host_turn test asserts rendered windows and frames"
    )]
    fn cooperative_current_thread_awt_renders_frames() -> Result<(), Box<dyn std::error::Error>> {
        let rt = crate::host_turn::runtime()?;
        let (java_home, _, _) =
            rt.block_on(ristretto_classloader::runtime::default_class_loader())?;
        let tmp = tempfile::tempdir()?;
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws)?;

        // Write AwtClassicDemo directly into the temp workspace
        let src = r#"
import java.awt.*;
public class AwtClassicDemo {
    public static void main(String[] args) {
        Frame frame = new Frame("Ristretto AWT Classic");
        frame.setLayout(new BorderLayout());
        Canvas canvas = new Canvas() {
            @Override
            public void paint(Graphics g) {
                g.setColor(new Color(0x2563EB));
                g.fillRect(0, 0, getWidth(), getHeight());
                g.setColor(Color.YELLOW);
                g.fillOval(20, 20, 80, 80);
            }
        };
        canvas.setPreferredSize(new Dimension(320, 200));
        frame.add(canvas, BorderLayout.CENTER);
        frame.pack();
        frame.setVisible(true);
        System.out.println("AwtClassicDemo frame opened.");
    }
}
"#;
        std::fs::write(ws.join("AwtClassicDemo.java"), src)?;

        let backend = Arc::new(HostBridgeDisplayBackend::new(800, 600));
        let console = Arc::new(SharedConsole::default());
        let paths = RuntimePaths {
            java_home,
            workspace: ws,
            languages: tmp.path().join("langs"),
        };
        let req = GuiStartRequest {
            java_version: 25,
            kind: "awt".to_string(),
            main_class: "AwtClassicDemo".to_string(),
            entry_file: None,
            args: Vec::new(),
            viewport_width: 800,
            viewport_height: 600,
            allow_remote_fetch: false,
            trust_all: false,
        };
        let mut fut = std::pin::pin!(run_gui_session_with_paths(
            req,
            paths,
            backend.clone(),
            console.clone(),
            Arc::new(Mutex::new(None)),
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut saw_frame = false;
        let mut captured_console = Vec::new();
        while std::time::Instant::now() < deadline {
            let poll = crate::host_turn::drive(&rt, fut.as_mut());
            captured_console.extend(console.drain());
            let frames = backend.take_dirty_frames();
            if !frames.is_empty() {
                saw_frame = true;
                break;
            }
            if poll.is_ready() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            saw_frame,
            "expected cooperative current_thread AWT session to emit dirty frames; windows={:?}, console={captured_console:?}",
            backend.window_snapshots()
        );
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "cooperative GUI audio test asserts PCM audio bridge output"
    )]
    fn cooperative_current_thread_audio_emits_pcm_chunks() -> Result<(), Box<dyn std::error::Error>>
    {
        let rt = crate::host_turn::runtime()?;
        let (java_home, _, _) =
            rt.block_on(ristretto_classloader::runtime::default_class_loader())?;
        let tmp = tempfile::tempdir()?;
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws)?;

        // Exercises the exact javax.sound.sampled SourceDataLine path JPC's AudioLayer uses
        // under the browser desktop's default SandboxPolicy.
        let src = r#"
import javax.sound.sampled.*;
public class WebAudioCheck {
    public static void main(String[] args) throws Exception {
        AudioFormat fmt = new AudioFormat(44100f, 16, 2, true, false);
        DataLine.Info info = new DataLine.Info(SourceDataLine.class, fmt);
        SourceDataLine line = (SourceDataLine) AudioSystem.getLine(info);
        line.open(fmt, 17640);
        line.start();
        byte[] buf = new byte[1024];
        for (int i = 0; i < buf.length; i += 4) {
            short s = (short) (Math.sin(i * 0.1) * 16000);
            buf[i] = (byte) (s & 0xFF);
            buf[i + 1] = (byte) ((s >>> 8) & 0xFF);
            buf[i + 2] = buf[i];
            buf[i + 3] = buf[i + 1];
        }
        line.write(buf, 0, buf.length);
        line.stop();
        line.close();
        System.out.println("WebAudioCheck done.");
    }
}
"#;
        std::fs::write(ws.join("WebAudioCheck.java"), src)?;

        let backend = Arc::new(HostBridgeDisplayBackend::new(640, 480));
        let console = Arc::new(SharedConsole::default());
        let paths = RuntimePaths {
            java_home,
            workspace: ws,
            languages: tmp.path().join("langs"),
        };
        let req = GuiStartRequest {
            java_version: 25,
            kind: "swing".to_string(),
            main_class: "WebAudioCheck".to_string(),
            entry_file: None,
            args: Vec::new(),
            viewport_width: 640,
            viewport_height: 480,
            allow_remote_fetch: false,
            trust_all: false,
        };
        let mut fut = std::pin::pin!(run_gui_session_with_paths(
            req,
            paths,
            backend.clone(),
            console.clone(),
            Arc::new(Mutex::new(None)),
        ));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut audible_samples = 0usize;
        let mut saw_rate = 0u32;
        let mut saw_channels = 0u16;
        let mut captured_console = Vec::new();
        while std::time::Instant::now() < deadline {
            let poll = crate::host_turn::drive(&rt, fut.as_mut());
            captured_console.extend(console.drain());
            for chunk in backend.take_audio_chunks() {
                if let AudioChunk::Pcm {
                    sample_rate,
                    channels,
                    samples,
                    ..
                } = chunk
                {
                    saw_rate = sample_rate;
                    saw_channels = channels;
                    audible_samples += samples.iter().filter(|&&s| s.abs() > 0.01).count();
                }
            }
            if audible_samples > 100 {
                break;
            }
            if poll.is_ready() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(
            audible_samples > 100 && saw_rate == 44_100 && saw_channels == 2,
            "expected sandboxed web runner to emit 44100 Hz stereo PCM audio; audible={audible_samples}, rate={saw_rate}, ch={saw_channels}, console={captured_console:?}"
        );
        Ok(())
    }
}
