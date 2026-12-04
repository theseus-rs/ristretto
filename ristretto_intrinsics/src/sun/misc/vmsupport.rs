use crate::jdk::internal::vm::vmsupport::{populate_agent_properties, vm_temporary_directory};
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/misc/VMSupport.getVMTemporaryDirectory()Ljava/lang/String;",
    LessThanOrEqual(JAVA_8)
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
    "sun/misc/VMSupport.initAgentProperties(Ljava/util/Properties;)Ljava/util/Properties;",
    LessThanOrEqual(JAVA_8)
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
        let (_vm, thread) = crate::test::java8_thread().await?;
        let value = get_vm_temporary_directory(thread, Parameters::default())
            .await?
            .expect("temp dir");
        assert_ne!(value.as_string()?, "");
        Ok(())
    }

    #[tokio::test]
    async fn test_init_agent_properties() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let props = thread.object("java/util/Properties", "", &[]).await?;
        let result = init_agent_properties(thread, Parameters::new(vec![props.clone()]))
            .await?
            .expect("props");
        assert_eq!(result, props);
        Ok(())
    }
}
