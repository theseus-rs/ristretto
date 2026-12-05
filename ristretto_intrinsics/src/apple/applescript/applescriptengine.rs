use ahash::AHashMap;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_gc::sync::RwLock;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Error, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

struct AppleScriptRegistry {
    next_handle: AtomicI64,
    contexts: RwLock<AHashMap<i64, Value>>,
}

impl AppleScriptRegistry {
    fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(|| Self {
            next_handle: AtomicI64::new(1),
            contexts: RwLock::new(AHashMap::new()),
        })
    }

    fn insert(&self, value: Value) -> i64 {
        let handle = self.next_handle.fetch_add(1, Ordering::Relaxed);
        self.contexts.write().insert(handle, value);
        handle
    }

    fn get(&self, handle: i64) -> Option<Value> {
        self.contexts.read().get(&handle).cloned()
    }

    fn remove(&self, handle: i64) {
        self.contexts.write().remove(&handle);
    }
}

async fn script_exception<T: Thread + 'static>(thread: &Arc<T>, message: &str) -> Error {
    match message.to_object(thread).await {
        Ok(msg_obj) => match thread
            .object(
                "javax/script/ScriptException",
                "Ljava/lang/String;",
                &[msg_obj],
            )
            .await
        {
            Ok(ex) => Error::Throwable(ex),
            Err(err) => err,
        },
        Err(err) => err,
    }
}

#[cfg(target_os = "macos")]
fn decode_file_url(url: &str) -> String {
    let raw = url
        .strip_prefix("file://localhost")
        .or_else(|| url.strip_prefix("file://"))
        .unwrap_or(url);
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'%')
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(h), Some(l)) = (hex_nibble(hi), hex_nibble(lo))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        if let Some(&b) = bytes.get(i) {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

#[cfg(target_os = "macos")]
fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
async fn run_osascript<T: Thread + 'static>(
    thread: &Arc<T>,
    args: &[&str],
) -> Result<Option<Value>> {
    let output = tokio::process::Command::new("/usr/bin/osascript")
        .args(args)
        .output()
        .await;
    let output = match output {
        Ok(out) => out,
        Err(err) => {
            return Err(
                script_exception(thread, &format!("Failed to execute osascript: {err}")).await,
            );
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let msg = if stderr.is_empty() {
            format!("AppleScript execution failed with status {}", output.status)
        } else {
            stderr
        };
        return Err(script_exception(thread, &msg).await);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trimmed = stdout.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Ok(Some(Value::Long(0)));
    }
    let result_obj = trimmed.to_object(thread).await?;
    let vm = thread.vm()?;
    let handle = AppleScriptRegistry::for_vm(&*vm)?.insert(result_obj);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "apple/applescript/AppleScriptEngine.createContextFrom(Ljava/lang/Object;)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_context_from<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let obj = parameters.pop()?;
    if obj.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    let handle = AppleScriptRegistry::for_vm(&*vm)?.insert(obj);
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "apple/applescript/AppleScriptEngine.createObjectFrom(J)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8)
)]
pub fn create_object_from<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop_long()?;
    if context == 0 {
        return Ok(Some(Value::Object(None)));
    }
    let vm = thread.vm()?;
    let value = AppleScriptRegistry::for_vm(&*vm)?
        .get(context)
        .unwrap_or(Value::Object(None));
    Ok(Some(value))
}

#[intrinsic_method(
    "apple/applescript/AppleScriptEngine.disposeContext(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn dispose_context<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let context = parameters.pop_long()?;
    if context != 0 {
        let vm = thread.vm()?;
        AppleScriptRegistry::for_vm(&*vm)?.remove(context);
    }
    Ok(None)
}

#[intrinsic_method(
    "apple/applescript/AppleScriptEngine.evalScript(Ljava/lang/String;J)J",
    LessThanOrEqual(JAVA_8)
)]
pub async fn eval_script<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _context = parameters.pop_long()?;
    let script_ref = parameters.pop_reference()?;
    let Some(script_obj) = script_ref else {
        return Ok(Some(Value::Long(0)));
    };
    let script = Value::Object(Some(script_obj)).as_string()?;

    #[cfg(target_os = "macos")]
    {
        run_osascript(&thread, &["-e", &script]).await
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = script;
        Err(script_exception(&thread, "AppleScript is only supported on macOS").await)
    }
}

#[intrinsic_method(
    "apple/applescript/AppleScriptEngine.evalScriptFromURL(Ljava/lang/String;J)J",
    LessThanOrEqual(JAVA_8)
)]
pub async fn eval_script_from_url<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _context = parameters.pop_long()?;
    let url_ref = parameters.pop_reference()?;
    let Some(url_obj) = url_ref else {
        return Ok(Some(Value::Long(0)));
    };
    let url = Value::Object(Some(url_obj)).as_string()?;

    #[cfg(target_os = "macos")]
    {
        let path = decode_file_url(&url);
        run_osascript(&thread, &[&path]).await
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        Err(script_exception(&thread, "AppleScript is only supported on macOS").await)
    }
}

#[intrinsic_method(
    "apple/applescript/AppleScriptEngine.initNative()V",
    LessThanOrEqual(JAVA_8)
)]
pub fn init_native<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_context_round_trip() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let null_handle =
            create_context_from(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(null_handle, Some(Value::Long(0)));
        assert_eq!(
            create_object_from(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Object(None))
        );

        let text = "hello".to_object(&thread).await?;
        let handle = create_context_from(thread.clone(), Parameters::new(vec![text.clone()]))?
            .expect("handle")
            .as_i64()?;
        assert!(handle >= 1);

        let restored =
            create_object_from(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;
        assert_eq!(restored, Some(text));

        assert_eq!(
            dispose_context(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?,
            None
        );
        assert_eq!(
            create_object_from(thread, Parameters::new(vec![Value::Long(handle)]))?,
            Some(Value::Object(None))
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_eval_script_null_returns_zero() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let res = eval_script(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )
        .await?;
        assert_eq!(res, Some(Value::Long(0)));

        let url_res = eval_script_from_url(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        )
        .await?;
        assert_eq!(url_res, Some(Value::Long(0)));
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn test_eval_script_macos() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let script = "return \"hello_applescript\"".to_object(&thread).await?;
        let handle = eval_script(
            thread.clone(),
            Parameters::new(vec![script, Value::Long(0)]),
        )
        .await?
        .expect("handle")
        .as_i64()?;
        assert!(handle >= 1);
        let obj = create_object_from(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
            .expect("result object");
        assert_eq!(obj.as_string()?, "hello_applescript");
        dispose_context(thread, Parameters::new(vec![Value::Long(handle)]))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn eval_file_url_decodes_path_and_reports_script_errors() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test script-π.applescript");
        let url = format!(
            "file://localhost{}/test%20script-%cf%80.applescript",
            dir.path().display()
        )
        .to_object(&thread)
        .await?;
        let arguments = || Parameters::new(vec![url.clone(), Value::Long(0)]);
        std::fs::write(&path, r#"return "from file""#)?;
        let handle = eval_script_from_url(thread.clone(), arguments())
            .await?
            .expect("file result")
            .as_i64()?;
        let result =
            create_object_from(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?
                .expect("result object");
        assert_eq!(result.as_string()?, "from file");
        dispose_context(thread.clone(), Parameters::new(vec![Value::Long(handle)]))?;

        std::fs::write(&path, r#"return """#)?;
        assert_eq!(
            eval_script_from_url(thread.clone(), arguments()).await?,
            Some(Value::Long(0))
        );
        std::fs::write(&path, r#"error "fixture failure""#)?;
        let failure = eval_script_from_url(thread, arguments())
            .await
            .expect_err("script failure");
        let Error::Throwable(exception) = failure else {
            return Err(failure);
        };
        let exception = exception.as_object_ref()?;
        assert_eq!(exception.class().name(), "javax/script/ScriptException");
        assert!(
            exception
                .value("detailMessage")?
                .as_string()?
                .contains("fixture failure")
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_init_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = init_native(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }
}
