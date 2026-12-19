use crate::sun::java2d::software::{ClipRegion, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method(
    "sun/java2d/windows/GDIBlitLoops.nativeBlit(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Lsun/java2d/pipe/Region;IIIIIIIIIZ)V",
    Any
)]
pub fn native_blit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _need_lut = parameters.pop_bool()?;
    let _bmask = parameters.pop_int()?;
    let _gmask = parameters.pop_int()?;
    let _rmask = parameters.pop_int()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let clip_val = parameters.pop()?;
    let dst_data = parameters.pop()?;
    let src_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    if width <= 0 || height <= 0 || src_data.is_null() || dst_data.is_null() {
        return Ok(None);
    }

    let vm = thread.vm()?;
    let Some(src_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &src_data)? else {
        return Ok(None);
    };
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &dst_data)? else {
        return Ok(None);
    };
    let clip = ClipRegion::from_region_value(&clip_val)?;
    if clip.is_empty() {
        return Ok(None);
    }

    let src_buf = src_desc.snapshot_argb()?;
    dst_desc.with_writer(|writer| {
        clip.for_each_clipped_rect(
            dst_x,
            dst_y,
            dst_x.saturating_add(width),
            dst_y.saturating_add(height),
            |rx0, ry0, rx1, ry1| {
                for dy in ry0..ry1 {
                    let sy = src_y + (dy - dst_y);
                    for dx in rx0..rx1 {
                        let sx = src_x + (dx - dst_x);
                        if sx >= 0
                            && sy >= 0
                            && usize::try_from(sx).unwrap_or(usize::MAX) < src_buf.width
                            && usize::try_from(sy).unwrap_or(usize::MAX) < src_buf.height
                        {
                            let argb = src_buf.get(sx, sy);
                            writer.write_argb(dx, dy, argb | 0xFF00_0000);
                        }
                    }
                }
            },
        );
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_native_blit() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = native_blit(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::from(false),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }
}
