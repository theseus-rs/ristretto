use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XWindowPeer.getJvmPID()I", Any)]
pub fn get_jvm_pid<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(not(target_family = "wasm"))]
    let pid = i32::try_from(std::process::id()).unwrap_or(1);
    #[cfg(target_family = "wasm")]
    let pid = 1;
    Ok(Some(Value::Int(pid)))
}

#[intrinsic_method("sun/awt/X11/XWindowPeer.getLocalHostname()Ljava/lang/String;", Any)]
pub async fn get_local_hostname<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let host = "localhost".to_object(&thread).await?;
    Ok(Some(host))
}
