use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{
    DesktopAction, JavaObject, JsBridge, JsValue, Parameters, Result, Thread, VM,
};
use std::sync::Arc;

fn js_bridge<V: VM + ?Sized>(vm: &V) -> Option<Arc<dyn JsBridge>> {
    vm.display_backend()?.js_bridge()
}

async fn js_value_to_java<T: Thread + 'static>(thread: &Arc<T>, val: JsValue) -> Result<Value> {
    match val {
        JsValue::Undefined | JsValue::Null => Ok(Value::Object(None)),
        JsValue::Bool(b) => {
            let boxed = thread
                .invoke(
                    "java/lang/Boolean",
                    "valueOf(Z)Ljava/lang/Boolean;",
                    &[Value::from(b)],
                )
                .await?
                .unwrap_or(Value::Object(None));
            Ok(boxed)
        }
        JsValue::Number(n) => {
            let boxed = thread
                .invoke(
                    "java/lang/Double",
                    "valueOf(D)Ljava/lang/Double;",
                    &[Value::Double(n)],
                )
                .await?
                .unwrap_or(Value::Object(None));
            Ok(boxed)
        }
        JsValue::String(s) => Ok(s.to_object(thread).await?),
        JsValue::Object(handle) => {
            let obj = thread
                .object(
                    "netscape/javascript/JSObject",
                    "J",
                    &[Value::Long(handle.cast_signed())],
                )
                .await?;
            Ok(obj)
        }
    }
}

fn java_to_js_value(val: &Value) -> JsValue {
    if val.is_null() {
        return JsValue::Null;
    }
    if let Ok(s) = val.as_string() {
        return JsValue::String(s);
    }
    if let Ok(obj) = val.as_object_ref() {
        let name = obj.class().name();
        match name {
            "java/lang/Boolean" => {
                if let Ok(v) = obj.value("value").and_then(|v| v.as_bool()) {
                    return JsValue::Bool(v);
                }
            }
            "java/lang/Integer" => {
                if let Ok(v) = obj.value("value").and_then(|v| v.as_i32()) {
                    return JsValue::Number(f64::from(v));
                }
            }
            "java/lang/Long" =>
            {
                #[expect(clippy::cast_precision_loss)]
                if let Ok(v) = obj.value("value").and_then(|v| v.as_i64()) {
                    return JsValue::Number(v as f64);
                }
            }
            "java/lang/Double" => {
                if let Ok(v) = obj.value("value").and_then(|v| v.as_f64()) {
                    return JsValue::Number(v);
                }
            }
            "java/lang/Float" => {
                if let Ok(v) = obj.value("value").and_then(|v| v.as_f32()) {
                    return JsValue::Number(f64::from(v));
                }
            }
            "netscape/javascript/JSObject" => {
                if let Ok(h) = obj.value("handle").and_then(|v| v.as_i64()) {
                    return JsValue::Object(h.cast_unsigned());
                }
            }
            _ => {}
        }
    }
    JsValue::String(format!("{val:?}"))
}

async fn throw_js_exception<T: Thread + 'static>(
    thread: &Arc<T>,
    msg: &str,
) -> Result<Option<Value>> {
    let msg_val = msg.to_object(thread).await?;
    let exc = thread
        .object(
            "netscape/javascript/JSException",
            "Ljava/lang/String;",
            &[msg_val],
        )
        .await?;
    Err(ristretto_types::Error::Throwable(exc))
}

#[intrinsic_method(
    "org/ristretto/applet/RistrettoAppletBridge.showDocument(Ljava/lang/String;Ljava/lang/String;)Z",
    Any
)]
pub fn show_document<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _target = parameters.pop()?;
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
    "org/ristretto/applet/RistrettoAppletBridge.showStatus(Ljava/lang/String;)V",
    Any
)]
pub fn show_status<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _status = parameters.pop()?;
    Ok(None)
}

#[intrinsic_method("netscape/javascript/JSObject.jsGetWindow()J", Any)]
pub fn js_get_window<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let handle = js_bridge(vm.as_ref())
        .and_then(|b| b.root_window().ok())
        .map_or(-1i64, u64::cast_signed);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "netscape/javascript/JSObject.jsEval(JLjava/lang/String;)Ljava/lang/Object;",
    Any
)]
pub async fn js_eval<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let script_val = parameters.pop()?;
    let _handle = parameters.pop_long()?.cast_unsigned();
    let script = if script_val.is_null() {
        String::new()
    } else {
        script_val.as_string()?
    };
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    match bridge.eval(&script) {
        Ok(val) => Ok(Some(js_value_to_java(&thread, val).await?)),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method(
    "netscape/javascript/JSObject.jsCall(JLjava/lang/String;[Ljava/lang/Object;)Ljava/lang/Object;",
    Any
)]
pub async fn js_call<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let args_val = parameters.pop()?;
    let method_val = parameters.pop()?;
    let handle = parameters.pop_long()?.cast_unsigned();
    let method = if method_val.is_null() {
        String::new()
    } else {
        method_val.as_string()?
    };
    let mut js_args = Vec::new();
    if !args_val.is_null() {
        let (_cls, elems) = args_val.as_class_vec_ref()?;
        for elem in &elems {
            js_args.push(java_to_js_value(elem));
        }
    }
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    match bridge.call(handle, &method, &js_args) {
        Ok(val) => Ok(Some(js_value_to_java(&thread, val).await?)),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method(
    "netscape/javascript/JSObject.jsGetMember(JLjava/lang/String;)Ljava/lang/Object;",
    Any
)]
pub async fn js_get_member<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_val = parameters.pop()?;
    let handle = parameters.pop_long()?.cast_unsigned();
    let name = if name_val.is_null() {
        String::new()
    } else {
        name_val.as_string()?
    };
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    match bridge.get_member(handle, &name) {
        Ok(val) => Ok(Some(js_value_to_java(&thread, val).await?)),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method(
    "netscape/javascript/JSObject.jsSetMember(JLjava/lang/String;Ljava/lang/Object;)V",
    Any
)]
pub async fn js_set_member<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let val = parameters.pop()?;
    let name_val = parameters.pop()?;
    let handle = parameters.pop_long()?.cast_unsigned();
    let name = if name_val.is_null() {
        String::new()
    } else {
        name_val.as_string()?
    };
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    let js_val = java_to_js_value(&val);
    match bridge.set_member(handle, &name, js_val) {
        Ok(()) => Ok(None),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method(
    "netscape/javascript/JSObject.jsRemoveMember(JLjava/lang/String;)V",
    Any
)]
pub async fn js_remove_member<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_val = parameters.pop()?;
    let handle = parameters.pop_long()?.cast_unsigned();
    let name = if name_val.is_null() {
        String::new()
    } else {
        name_val.as_string()?
    };
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    match bridge.remove_member(handle, &name) {
        Ok(()) => Ok(None),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method("netscape/javascript/JSObject.jsGetSlot(JI)Ljava/lang/Object;", Any)]
pub async fn js_get_slot<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let index = parameters.pop_int()?;
    let handle = parameters.pop_long()?.cast_unsigned();
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    match bridge.get_slot(handle, index) {
        Ok(val) => Ok(Some(js_value_to_java(&thread, val).await?)),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method("netscape/javascript/JSObject.jsSetSlot(JILjava/lang/Object;)V", Any)]
pub async fn js_set_slot<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let val = parameters.pop()?;
    let index = parameters.pop_int()?;
    let handle = parameters.pop_long()?.cast_unsigned();
    let vm = thread.vm()?;
    let Some(bridge) = js_bridge(vm.as_ref()) else {
        return throw_js_exception(&thread, "No JavaScript bridge available").await;
    };
    let js_val = java_to_js_value(&val);
    match bridge.set_slot(handle, index, js_val) {
        Ok(()) => Ok(None),
        Err(err) => throw_js_exception(&thread, &err.to_string()).await,
    }
}

#[intrinsic_method("netscape/javascript/JSObject.jsToString(J)Ljava/lang/String;", Any)]
pub async fn js_to_string<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let handle = parameters.pop_long()?.cast_unsigned();
    let vm = thread.vm()?;
    let text = js_bridge(vm.as_ref())
        .and_then(|b| match b.call(handle, "toString", &[]) {
            Ok(JsValue::String(s)) => Some(s),
            _ => None,
        })
        .unwrap_or_else(|| format!("[object JSObject#{handle}]"));
    Ok(Some(text.to_object(&thread).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::VerifyMode;
    use ristretto_classloader::{ClassPath, DEFAULT_JAVA_VERSION, Reference};
    use ristretto_gc::GarbageCollector;
    use ristretto_types::{
        ClipboardData, CursorKind, DisplayBackend, DisplayEvent, FileDialogRequest,
        HeadlessDisplayBackend, Modifiers, Rect, ScreenInfo, SelectedFile, WindowConfig,
        WindowGeometry, WindowId, WindowState,
    };
    use ristretto_vm::{ConfigurationBuilder, Thread as VmThread, VM as ConcreteVm};
    use std::any::Any;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    #[derive(Debug)]
    struct MockJsBridge {
        mode: AtomicU8,
        fail: AtomicBool,
    }

    impl MockJsBridge {
        fn new() -> Self {
            Self {
                mode: AtomicU8::new(0),
                fail: AtomicBool::new(false),
            }
        }

        fn value(&self) -> Result<JsValue> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(ristretto_types::Error::InternalError("js failure".into()));
            }
            Ok(match self.mode.load(Ordering::Relaxed) {
                0 => JsValue::String("ok".to_string()),
                1 => JsValue::Bool(true),
                2 => JsValue::Number(42.5),
                3 => JsValue::Null,
                4 => JsValue::Undefined,
                _ => JsValue::Object(99),
            })
        }
    }

    impl JsBridge for MockJsBridge {
        fn root_window(&self) -> Result<u64> {
            Ok(77)
        }

        fn eval(&self, _script: &str) -> Result<JsValue> {
            self.value()
        }

        fn get_member(&self, _handle: u64, _name: &str) -> Result<JsValue> {
            self.value()
        }

        fn set_member(&self, _handle: u64, _name: &str, _value: JsValue) -> Result<()> {
            if self.fail.load(Ordering::Relaxed) {
                Err(ristretto_types::Error::InternalError("set fail".into()))
            } else {
                Ok(())
            }
        }

        fn remove_member(&self, _handle: u64, _name: &str) -> Result<()> {
            if self.fail.load(Ordering::Relaxed) {
                Err(ristretto_types::Error::InternalError("rm fail".into()))
            } else {
                Ok(())
            }
        }

        fn get_slot(&self, _handle: u64, _index: i32) -> Result<JsValue> {
            self.value()
        }

        fn set_slot(&self, _handle: u64, _index: i32, _value: JsValue) -> Result<()> {
            if self.fail.load(Ordering::Relaxed) {
                Err(ristretto_types::Error::InternalError("slot fail".into()))
            } else {
                Ok(())
            }
        }

        fn call(&self, _handle: u64, _method: &str, _args: &[JsValue]) -> Result<JsValue> {
            self.value()
        }
    }

    #[derive(Debug)]
    struct MockDisplayBackend {
        bridge: Arc<MockJsBridge>,
    }

    #[expect(clippy::renamed_function_params)]
    impl DisplayBackend for MockDisplayBackend {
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
        fn show_file_dialog(&self, r: FileDialogRequest) -> Result<Option<Vec<SelectedFile>>> {
            HeadlessDisplayBackend.show_file_dialog(r)
        }
        fn desktop_action(&self, _action: DesktopAction) -> Result<bool> {
            Ok(true)
        }
        fn js_bridge(&self) -> Option<Arc<dyn JsBridge>> {
            Some(self.bridge.clone())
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
    async fn test_applet_bridge_with_and_without_js_bridge() -> Result<()> {
        // Without DisplayBackend / JsBridge
        let (_vm0, thread0) = crate::test::thread().await?;
        let url0 = "https://example.com".to_object(&thread0).await?;
        assert_eq!(
            show_document(
                thread0.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            show_document(
                thread0.clone(),
                Parameters::new(vec![url0, Value::Object(None)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            show_status(thread0.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            js_get_window(thread0.clone(), Parameters::default())?,
            Some(Value::Long(-1))
        );
        let fallback_str = js_to_string(thread0.clone(), Parameters::new(vec![Value::Long(5)]))
            .await?
            .expect("str");
        assert_eq!(fallback_str.as_string()?, "[object JSObject#5]");
        assert!(
            js_eval(
                thread0.clone(),
                Parameters::new(vec![Value::Long(1), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            js_call(
                thread0.clone(),
                Parameters::new(vec![
                    Value::Long(1),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            js_get_member(
                thread0.clone(),
                Parameters::new(vec![Value::Long(1), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            js_set_member(
                thread0.clone(),
                Parameters::new(vec![
                    Value::Long(1),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            js_remove_member(
                thread0.clone(),
                Parameters::new(vec![Value::Long(1), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            js_get_slot(
                thread0.clone(),
                Parameters::new(vec![Value::Long(1), Value::Int(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            js_set_slot(
                thread0,
                Parameters::new(vec![Value::Long(1), Value::Int(0), Value::Object(None)]),
            )
            .await
            .is_err()
        );

        // With MockDisplayBackend + MockJsBridge
        let bridge = Arc::new(MockJsBridge::new());
        let backend = Arc::new(MockDisplayBackend {
            bridge: bridge.clone(),
        });
        let (vm, thread) = thread_with_backend(backend).await?;

        let url = "https://example.com".to_object(&thread).await?;
        let target = "_blank".to_object(&thread).await?;
        assert_eq!(
            show_document(thread.clone(), Parameters::new(vec![url, target]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            js_get_window(thread.clone(), Parameters::default())?,
            Some(Value::Long(77))
        );

        // Test all java_to_js_value conversions
        let j_str = "hello".to_object(&thread).await?;
        let j_bool = thread
            .try_invoke(
                "java/lang/Boolean",
                "valueOf(Z)Ljava/lang/Boolean;",
                &[Value::from(true)],
            )
            .await?;
        let j_int = thread
            .try_invoke(
                "java/lang/Integer",
                "valueOf(I)Ljava/lang/Integer;",
                &[Value::Int(9)],
            )
            .await?;
        let j_long = thread
            .try_invoke(
                "java/lang/Long",
                "valueOf(J)Ljava/lang/Long;",
                &[Value::Long(100)],
            )
            .await?;
        let j_double = thread
            .try_invoke(
                "java/lang/Double",
                "valueOf(D)Ljava/lang/Double;",
                &[Value::Double(3.5)],
            )
            .await?;
        let j_float = thread
            .try_invoke(
                "java/lang/Float",
                "valueOf(F)Ljava/lang/Float;",
                &[Value::Float(1.5)],
            )
            .await?;
        let j_obj = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        assert_eq!(java_to_js_value(&Value::Object(None)), JsValue::Null);
        assert_eq!(
            java_to_js_value(&j_str),
            JsValue::String("hello".to_string())
        );
        assert_eq!(java_to_js_value(&j_bool), JsValue::Bool(true));
        assert_eq!(java_to_js_value(&j_int), JsValue::Number(9.0));
        assert_eq!(java_to_js_value(&j_long), JsValue::Number(100.0));
        assert_eq!(java_to_js_value(&j_double), JsValue::Number(3.5));
        assert_eq!(java_to_js_value(&j_float), JsValue::Number(1.5));
        assert!(matches!(java_to_js_value(&j_obj), JsValue::String(_)));

        // Exercise js_eval across all JsValue variants (String, Bool, Number, Null, Undefined)
        let script = "1 + 1".to_object(&thread).await?;
        for mode in 0..=4u8 {
            bridge.mode.store(mode, Ordering::Relaxed);
            let res = js_eval(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), script.clone()]),
            )
            .await?;
            assert!(res.is_some());
        }
        bridge.mode.store(0, Ordering::Relaxed);

        // js_call with Object[] args
        let obj_cls = thread.class("[Ljava/lang/Object;").await?;
        let args_arr = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((obj_cls, vec![j_str.clone(), j_int, Value::Object(None)]))?,
        )
        .await?;
        let method = "doWork".to_object(&thread).await?;
        let called = js_call(
            thread.clone(),
            Parameters::new(vec![Value::Long(77), method.clone(), args_arr]),
        )
        .await?
        .expect("call");
        assert_eq!(called.as_string()?, "ok");

        // js_get_member, js_set_member, js_remove_member, js_get_slot, js_set_slot, js_to_string
        let prop = "title".to_object(&thread).await?;
        assert_eq!(
            js_get_member(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), prop.clone()]),
            )
            .await?
            .expect("member")
            .as_string()?,
            "ok"
        );
        assert_eq!(
            js_set_member(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), prop.clone(), j_str.clone()]),
            )
            .await?,
            None
        );
        assert_eq!(
            js_remove_member(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), prop.clone()]),
            )
            .await?,
            None
        );
        assert_eq!(
            js_get_slot(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), Value::Int(0)]),
            )
            .await?
            .expect("slot")
            .as_string()?,
            "ok"
        );
        assert_eq!(
            js_set_slot(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), Value::Int(0), j_str.clone()]),
            )
            .await?,
            None
        );
        assert_eq!(
            js_to_string(thread.clone(), Parameters::new(vec![Value::Long(77)]))
                .await?
                .expect("toString")
                .as_string()?,
            "ok"
        );

        // Error paths when bridge returns Err
        bridge.fail.store(true, Ordering::Relaxed);
        assert!(
            js_eval(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), script]),
            )
            .await
            .is_err()
        );
        assert!(
            js_call(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), method, Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            js_get_member(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), prop.clone()]),
            )
            .await
            .is_err()
        );
        assert!(
            js_set_member(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), prop.clone(), j_str.clone()]),
            )
            .await
            .is_err()
        );
        assert!(
            js_remove_member(thread.clone(), Parameters::new(vec![Value::Long(77), prop]),)
                .await
                .is_err()
        );
        assert!(
            js_get_slot(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), Value::Int(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            js_set_slot(
                thread.clone(),
                Parameters::new(vec![Value::Long(77), Value::Int(0), j_str]),
            )
            .await
            .is_err()
        );
        assert_eq!(
            js_to_string(thread.clone(), Parameters::new(vec![Value::Long(77)]))
                .await?
                .expect("fallback")
                .as_string()?,
            "[object JSObject#77]"
        );

        // Exercise JsValue::Object conversion (lines 40-47; may err if JSObject class is absent)
        let _ = js_value_to_java(&thread, JsValue::Object(99)).await;

        // Exercise all forwarding DisplayBackend methods on MockDisplayBackend
        let backend = MockDisplayBackend {
            bridge: Arc::new(MockJsBridge::new()),
        };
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
        let _ = backend.show_file_dialog(FileDialogRequest::default());
        assert!(backend.as_any().is::<MockDisplayBackend>());
        Ok(())
    }
}
