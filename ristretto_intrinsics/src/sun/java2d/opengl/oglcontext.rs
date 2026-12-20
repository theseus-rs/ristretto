use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/java2d/opengl/OGLContext.getOGLIdString()Ljava/lang/String;", Any)]
pub async fn get_ogl_id_string<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let id = "Ristretto Software OpenGL".to_object(&thread).await?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_get_ogl_id_string() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(value) = get_ogl_id_string(thread, Parameters::default()).await? else {
            panic!("expected OpenGL id string");
        };
        assert_eq!(value.as_string()?, "Ristretto Software OpenGL");
        Ok(())
    }
}
