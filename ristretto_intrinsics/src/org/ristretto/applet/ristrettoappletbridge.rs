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
