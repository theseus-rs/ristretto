use crate::sun::java2d::software::Java2DState;
use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// Jules tile dimension (32x32 alpha coverage bytes).
const TILE_SIZE: i32 = 32;

#[intrinsic_method(
    "sun/java2d/jules/JulesAATileGenerator.freePixmanImgPtr(J)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn free_pixman_img_ptr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixman_img_ptr = parameters.pop_long()?;
    if pixman_img_ptr != 0 {
        let vm = thread.vm()?;
        let state = Java2DState::for_vm(vm.as_ref())?;
        state.pixman_handles.write().remove(&pixman_img_ptr);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/jules/JulesAATileGenerator.rasterizeTrapezoidsNative(J[I[II[BII)J",
    LessThanOrEqual(JAVA_8)
)]
pub fn rasterize_trapezoids_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y_off = parameters.pop_int()?;
    let x_off = parameters.pop_int()?;
    let buffer_val = parameters.pop()?;
    let trap_cnt = parameters.pop_int()?;
    let trap_pos_val = parameters.pop()?;
    let traps_val = parameters.pop()?;
    let mut pixman_image_ptr = parameters.pop_long()?;

    let vm = thread.vm()?;
    let state = Java2DState::for_vm(vm.as_ref())?;
    if pixman_image_ptr == 0 {
        pixman_image_ptr = state.next_handle();
        state.pixman_handles.write().insert(pixman_image_ptr, ());
    }

    if buffer_val.is_null() || traps_val.is_null() || trap_pos_val.is_null() || trap_cnt <= 0 {
        return Ok(Some(Value::Long(pixman_image_ptr)));
    }

    let traps: Vec<i32> = traps_val.as_int_vec_ref()?.to_vec();
    let trap_pos: Vec<i32> = trap_pos_val.as_int_vec_ref()?.to_vec();
    let count = usize::try_from(trap_cnt).unwrap_or(0).min(trap_pos.len());

    // TrapezoidList stores a five-int header followed by ten 16.16 coordinates per trap.
    // The tile's indices are relative to the first trapezoid.
    let records = traps.get(5..).unwrap_or_default().as_chunks::<10>().0;
    let trap_count = traps
        .first()
        .and_then(|n| usize::try_from(*n).ok())
        .unwrap_or_default();
    let mut tile = [0u8; (TILE_SIZE * TILE_SIZE) as usize];
    for &raw_idx in trap_pos.iter().take(count) {
        let Ok(index) = usize::try_from(raw_idx) else {
            continue;
        };
        let Some(coords) = records.get(index).filter(|_| index < trap_count) else {
            continue;
        };
        let [
            top,
            bottom,
            left_top_x,
            left_top_y,
            left_bot_x,
            left_bot_y,
            right_top_x,
            right_top_y,
            right_bot_x,
            right_bot_y,
        ] = coords.map(|fixed| f64::from(fixed) / 65_536.0);

        for ty in 0..TILE_SIZE {
            let py = f64::from(y_off) + f64::from(ty);
            let y_cov = (bottom.min(py + 1.0) - top.max(py)).clamp(0.0, 1.0);
            if y_cov <= 0.0 {
                continue;
            }
            let sy = py + 0.5;
            let lx = if (left_bot_y - left_top_y).abs() < 1e-6 {
                left_top_x
            } else {
                (sy - left_top_y).mul_add(
                    left_bot_x - left_top_x,
                    left_top_x * (left_bot_y - left_top_y),
                ) / (left_bot_y - left_top_y)
            };
            let rx = if (right_bot_y - right_top_y).abs() < 1e-6 {
                right_top_x
            } else {
                (sy - right_top_y).mul_add(
                    right_bot_x - right_top_x,
                    right_top_x * (right_bot_y - right_top_y),
                ) / (right_bot_y - right_top_y)
            };
            for tx in 0..TILE_SIZE {
                let px = f64::from(x_off) + f64::from(tx);
                let x_cov = (rx.min(px + 1.0) - lx.max(px)).clamp(0.0, 1.0);
                if x_cov <= 0.0 {
                    continue;
                }
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let add = f64::mul_add(x_cov * y_cov, 255.0, 0.5).clamp(0.0, 255.0) as u8;
                let idx = usize::try_from(ty * TILE_SIZE + tx).unwrap_or(0);
                if let Some(cell) = tile.get_mut(idx) {
                    *cell = cell.saturating_add(add);
                }
            }
        }
    }

    let mut buf = buffer_val.as_byte_vec_mut()?;
    for (dst, &src) in buf.iter_mut().zip(tile.iter()) {
        *dst = src.cast_signed();
    }
    Ok(Some(Value::Long(pixman_image_ptr)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tile_indices_select_trapezoids_and_preserve_antialias_coverage() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::VM;

        let (vm, thread) = crate::test::java8_thread().await?;
        let gc = vm.garbage_collector();
        // The selected rectangle covers x=[4.5, 6), y=[3.5, 4.5) in a tile at (4, 3).
        // The first rectangle is opaque across the tile and must never contribute.
        let mut data = vec![2i32, 4, 3, 36, 35];
        data.extend([3, 35, 4, 3, 4, 35, 36, 3, 36, 35].map(|n| n * 65_536));
        data.extend([7, 9, 9, 7, 9, 9, 12, 7, 12, 9].map(|n| n * 32_768));
        let traps = Value::new_object(gc, Reference::from(data));
        let positions = Value::new_object(gc, Reference::from(vec![1i32]));
        let buffer = Value::new_object(gc, Reference::from(vec![0i8; 1024]));
        let mut handle = 0;
        for _ in 0..2 {
            let value = rasterize_trapezoids_native(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(handle),
                    traps.clone(),
                    positions.clone(),
                    Value::Int(1),
                    buffer.clone(),
                    Value::Int(4),
                    Value::Int(3),
                ]),
            )?
            .unwrap();
            let returned = value.as_i64()?;
            assert_ne!(returned, 0);
            if handle != 0 {
                assert_eq!(returned, handle);
            }
            handle = returned;
            let pixels = buffer.as_byte_vec_ref()?;
            for (i, byte) in pixels.iter().enumerate() {
                let expected = match i {
                    0 | 32 => 64,
                    1 | 33 => 128,
                    _ => 0,
                };
                assert_eq!(byte.cast_unsigned(), expected, "tile pixel {i}");
            }
        }
        free_pixman_img_ptr(thread, Parameters::new(vec![Value::Long(handle)]))?;
        assert!(
            !Java2DState::for_vm(vm.as_ref())?
                .pixman_handles
                .read()
                .contains_key(&handle)
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_free_pixman_img_ptr() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = free_pixman_img_ptr(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_rasterize_trapezoids_native() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = rasterize_trapezoids_native(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert!(matches!(result, Some(Value::Long(ptr)) if ptr != 0));
        Ok(())
    }
}
