use crate::sun::java2d::software::ClipRegion;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

fn extract_region_from_iterator(ri: &Value) -> Result<ClipRegion> {
    if ri.is_null() {
        return Ok(ClipRegion::empty());
    }
    let region_val = ri
        .as_object_ref()?
        .value("region")
        .unwrap_or_else(|_| Value::null());
    ClipRegion::from_region_value(&region_val)
}

#[intrinsic_method(
    "sun/java2d/pipe/SpanClipRenderer.eraseTile(Lsun/java2d/pipe/RegionIterator;[BII[I)V",
    Any
)]
pub fn erase_tile<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let band_val = parameters.pop()?;
    let tsize = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let alpha_val = parameters.pop()?;
    let ri = parameters.pop()?;
    let _this = parameters.pop().ok();

    if band_val.is_null() || alpha_val.is_null() || tsize <= 0 || offset < 0 {
        return Ok(None);
    }
    let clip = extract_region_from_iterator(&ri)?;
    let (bx0, by0, bx1, by1) = {
        let band = band_val.as_int_vec_ref()?;
        (
            band.first().copied().unwrap_or(0),
            band.get(1).copied().unwrap_or(0),
            band.get(2).copied().unwrap_or(0),
            band.get(3).copied().unwrap_or(0),
        )
    };
    if bx0 >= bx1 || by0 >= by1 {
        return Ok(None);
    }

    let off_u = usize::try_from(offset).unwrap_or(0);
    let stride = usize::try_from(tsize).unwrap_or(0);
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    {
        let mut alpha = alpha_val.as_byte_vec_mut()?;
        for y in by0..by1 {
            let row = usize::try_from(y - by0).unwrap_or(0);
            for x in bx0..bx1 {
                let col = usize::try_from(x - bx0).unwrap_or(0);
                if clip.contains(x, y) {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x + 1);
                    max_y = max_y.max(y + 1);
                } else if let Some(slot) = alpha.get_mut(off_u + row * stride + col) {
                    *slot = 0;
                }
            }
        }
    }

    let mut band = band_val.as_int_vec_mut()?;
    if min_x < max_x && min_y < max_y {
        for (slot, val) in band.iter_mut().zip([min_x, min_y, max_x, max_y]) {
            *slot = val;
        }
    } else {
        if let Some(s) = band.get_mut(2) {
            *s = bx0;
        }
        if let Some(s) = band.get_mut(3) {
            *s = by0;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/pipe/SpanClipRenderer.fillTile(Lsun/java2d/pipe/RegionIterator;[BII[I)V",
    Any
)]
pub fn fill_tile<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let band_val = parameters.pop()?;
    let tsize = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let alpha_val = parameters.pop()?;
    let ri = parameters.pop()?;
    let _this = parameters.pop().ok();

    if band_val.is_null() || alpha_val.is_null() || tsize <= 0 || offset < 0 {
        return Ok(None);
    }
    let clip = extract_region_from_iterator(&ri)?;
    let (bx0, by0, bx1, by1) = {
        let band = band_val.as_int_vec_ref()?;
        (
            band.first().copied().unwrap_or(0),
            band.get(1).copied().unwrap_or(0),
            band.get(2).copied().unwrap_or(0),
            band.get(3).copied().unwrap_or(0),
        )
    };
    if bx0 >= bx1 || by0 >= by1 {
        return Ok(None);
    }

    let off_u = usize::try_from(offset).unwrap_or(0);
    let stride = usize::try_from(tsize).unwrap_or(0);
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    {
        let mut alpha = alpha_val.as_byte_vec_mut()?;
        // Clear tile area first.
        for y in by0..by1 {
            let row = usize::try_from(y - by0).unwrap_or(0);
            for x in bx0..bx1 {
                let col = usize::try_from(x - bx0).unwrap_or(0);
                if let Some(slot) = alpha.get_mut(off_u + row * stride + col) {
                    *slot = 0;
                }
            }
        }
        // Fill intersecting clip rectangles with 0xFF (-1i8).
        clip.for_each_clipped_rect(bx0, by0, bx1, by1, |rx0, ry0, rx1, ry1| {
            min_x = min_x.min(rx0);
            min_y = min_y.min(ry0);
            max_x = max_x.max(rx1);
            max_y = max_y.max(ry1);
            for y in ry0..ry1 {
                let row = usize::try_from(y - by0).unwrap_or(0);
                for x in rx0..rx1 {
                    let col = usize::try_from(x - bx0).unwrap_or(0);
                    if let Some(slot) = alpha.get_mut(off_u + row * stride + col) {
                        *slot = -1;
                    }
                }
            }
        });
    }

    let mut band = band_val.as_int_vec_mut()?;
    if min_x < max_x && min_y < max_y {
        for (slot, val) in band.iter_mut().zip([min_x, min_y, max_x, max_y]) {
            *slot = val;
        }
    } else {
        if let Some(s) = band.get_mut(2) {
            *s = bx0;
        }
        if let Some(s) = band.get_mut(3) {
            *s = by0;
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/pipe/SpanClipRenderer.initIDs(Ljava/lang/Class;Ljava/lang/Class;)V",
    Any
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_erase_tile() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = erase_tile(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_fill_tile() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = fill_tile(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }
}
