use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

/// Returns the temporary directory path used by the VM (`java.io.tmpdir` or OS temp dir).
pub(crate) fn vm_temporary_directory<V: VM>(vm: &V) -> String {
    if let Some(dir) = vm.system_properties().get("java.io.tmpdir")
        && !dir.is_empty()
    {
        return dir.clone();
    }
    #[cfg(target_family = "wasm")]
    let dir = std::env::var("TMPDIR").unwrap_or_default();
    #[cfg(not(target_family = "wasm"))]
    let dir = std::env::temp_dir().to_string_lossy().into_owned();
    if dir.is_empty() {
        "/tmp".to_string()
    } else {
        dir
    }
}

/// Populates a `java.util.Properties` instance with standard VM agent properties and returns it.
pub(crate) async fn populate_agent_properties<T: Thread + 'static>(
    thread: &Arc<T>,
    props: Value,
) -> Result<Value> {
    if props.is_null() {
        return Err(NullPointerException(Some("properties is null".to_string())).into());
    }

    let vm = thread.vm()?;
    let jvm_args = vm.runtime_arguments().join(" ");
    let java_command = vm
        .system_properties()
        .get("sun.java.command")
        .cloned()
        .unwrap_or_default();

    for (key, value) in [
        ("sun.jvm.args", jvm_args.as_str()),
        ("sun.jvm.flags", ""),
        ("sun.java.command", java_command.as_str()),
    ] {
        let key_obj = key.to_object(thread).await?;
        let val_obj = value.to_object(thread).await?;
        thread
            .try_invoke(
                "java/util/Properties",
                "setProperty(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/Object;",
                &[props.clone(), key_obj, val_obj],
            )
            .await?;
    }

    Ok(props)
}

#[intrinsic_method(
    "jdk/internal/vm/VMSupport.getVMTemporaryDirectory()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_vm_temporary_directory<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let dir = vm_temporary_directory(&*vm);
    let value = dir.to_object(&thread).await?;
    Ok(Some(value))
}

#[intrinsic_method(
    "jdk/internal/vm/VMSupport.initAgentProperties(Ljava/util/Properties;)Ljava/util/Properties;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn init_agent_properties<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let props = parameters.pop()?;
    let result = populate_agent_properties(&thread, props).await?;
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_vm_temporary_directory() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let value = get_vm_temporary_directory(thread, Parameters::default())
            .await?
            .expect("temp dir");
        assert_ne!(value.as_string()?, "");
        Ok(())
    }

    #[tokio::test]
    async fn test_init_agent_properties() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let props = thread.object("java/util/Properties", "", &[]).await?;
        let result = init_agent_properties(thread.clone(), Parameters::new(vec![props.clone()]))
            .await?
            .expect("props");
        assert_eq!(result, props);

        let key = "sun.jvm.args".to_object(&thread).await?;
        let jvm_args = thread
            .try_invoke(
                "java/util/Properties",
                "getProperty(Ljava/lang/String;)Ljava/lang/String;",
                &[result, key],
            )
            .await?;
        assert!(!jvm_args.is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_init_agent_properties_null_throws_npe() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            init_agent_properties(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(matches!(
            result,
            Err(ristretto_types::Error::JavaError(NullPointerException(_)))
        ));
    }

    #[tokio::test]
    async fn test_vm_temporary_directory_uses_system_property() -> Result<()> {
        let mut props = ahash::AHashMap::default();
        props.insert("java.io.tmpdir".to_string(), "/custom/tmp/dir".to_string());
        let config = ristretto_vm::ConfigurationBuilder::new()
            .system_properties(props)
            .build()?;
        let vm = ristretto_vm::VM::new(config).await?;
        assert_eq!(vm_temporary_directory(&*vm), "/custom/tmp/dir");
        Ok(())
    }
}
