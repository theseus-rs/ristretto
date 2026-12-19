use crate::sun::java2d::pipe::buffered_pipeline::draw_poly_direct;
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/metal/MTLRenderer.drawPoly([I[IIZII)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn draw_poly<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let is_closed = parameters.pop_bool()?;
    let n_points = parameters.pop_int()?;
    let y_points = parameters.pop()?;
    let x_points = parameters.pop()?;
    let _this = parameters.pop().ok();

    if x_points.is_null() || y_points.is_null() || n_points < 2 {
        return Ok(None);
    }
    let xs = x_points.as_int_vec_ref()?.to_vec();
    let ys = y_points.as_int_vec_ref()?.to_vec();
    let vm = thread.vm()?;
    draw_poly_direct(vm.as_ref(), &xs, &ys, n_points, is_closed, trans_x, trans_y)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_draw_poly() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            draw_poly(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::from(false),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
