use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/awt/image/ImageRepresentation.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[expect(clippy::too_many_lines)]
#[intrinsic_method(
    "sun/awt/image/ImageRepresentation.setDiffICM(IIII[IIILjava/awt/image/IndexColorModel;[BIILsun/awt/image/ByteComponentRaster;I)Z",
    Any
)]
pub fn set_diff_icm<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let chan_off = parameters.pop_int()?;
    let bct_val = parameters.pop()?;
    let scansize = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let pix_val = parameters.pop()?;
    let icm_val = parameters.pop()?;
    let num_lut = parameters.pop_int()?;
    let trans_pix = parameters.pop_int()?;
    let lut_val = parameters.pop()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let Ok(this_ir) = parameters.pop() else {
        return Ok(Some(Value::from(false)));
    };

    if this_ir.is_null()
        || lut_val.is_null()
        || icm_val.is_null()
        || pix_val.is_null()
        || bct_val.is_null()
        || width <= 0
        || height <= 0
    {
        return Ok(Some(Value::from(false)));
    }

    let icm_rgb: Vec<i32> = {
        let icm = icm_val.as_object_ref()?;
        let rgb_val = icm.value("rgb")?;
        if rgb_val.is_null() {
            return Ok(Some(Value::from(false)));
        }
        rgb_val.as_int_vec_ref()?.to_vec()
    };

    let (bct_data_val, pixel_stride, scanline_stride) = {
        let bct = bct_val.as_object_ref()?;
        let data = bct.value("data")?;
        let ps = bct.value("pixelStride")?.as_i32()?;
        let ss = bct.value("scanlineStride")?.as_i32()?;
        (data, ps, ss)
    };
    if bct_data_val.is_null() {
        return Ok(Some(Value::from(false)));
    }

    let pix: Vec<u8> = pix_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let mut lut: Vec<i32> = lut_val.as_int_vec_ref()?.to_vec();
    let max_lut = i32::try_from(lut.len()).unwrap_or(0);
    let mut cur_num = num_lut.clamp(0, max_lut);
    let mut cur_trans = trans_pix;
    let mut map = [-1i16; 256];

    let mut writes: Vec<(usize, i8)> = Vec::with_capacity(
        usize::try_from(width)
            .unwrap_or(0)
            .saturating_mul(usize::try_from(height).unwrap_or(0)),
    );

    for row in 0..height {
        for col in 0..width {
            let src_off = off + row * scansize + col;
            let Some(src_idx_u) = usize::try_from(src_off)
                .ok()
                .and_then(|i| pix.get(i).copied())
                .map(usize::from)
            else {
                return Ok(Some(Value::from(false)));
            };
            let mapped = map.get(src_idx_u).copied().unwrap_or(-1);
            let dst_idx = if mapped >= 0 {
                mapped
            } else {
                let rgb = icm_rgb.get(src_idx_u).copied().unwrap_or(0);
                let alpha = (rgb.cast_unsigned()) >> 24;
                let assigned = if alpha == 0 {
                    if cur_trans >= 0 {
                        cur_trans
                    } else if cur_num < max_lut {
                        let slot_idx = usize::try_from(cur_num).unwrap_or(0);
                        if let Some(s) = lut.get_mut(slot_idx) {
                            *s = 0;
                        }
                        cur_trans = cur_num;
                        cur_num += 1;
                        cur_trans
                    } else {
                        return Ok(Some(Value::from(false)));
                    }
                } else if alpha < 255 {
                    // Translucent alpha incompatible with 8-bit bitmask LUT -> convert to RGB.
                    return Ok(Some(Value::from(false)));
                } else {
                    let cur_num_u = usize::try_from(cur_num).unwrap_or(0);
                    let mut found = None;
                    for (k, &entry) in lut.iter().take(cur_num_u).enumerate() {
                        if cur_trans >= 0 && i32::try_from(k).ok() == Some(cur_trans) {
                            continue;
                        }
                        if entry == rgb {
                            found = i32::try_from(k).ok();
                            break;
                        }
                    }
                    if let Some(k) = found {
                        k
                    } else if cur_num < max_lut {
                        let slot_idx = usize::try_from(cur_num).unwrap_or(0);
                        if let Some(s) = lut.get_mut(slot_idx) {
                            *s = rgb;
                        }
                        let k = cur_num;
                        cur_num += 1;
                        k
                    } else {
                        return Ok(Some(Value::from(false)));
                    }
                };
                let assigned_i16 = i16::try_from(assigned).unwrap_or(0);
                if let Some(m) = map.get_mut(src_idx_u) {
                    *m = assigned_i16;
                }
                assigned_i16
            };

            let dst_off = chan_off + (dst_y + row) * scanline_stride + (dst_x + col) * pixel_stride;
            if let Ok(dst_off_u) = usize::try_from(dst_off) {
                let byte_val = u8::try_from(dst_idx & 0xFF).unwrap_or(0).cast_signed();
                writes.push((dst_off_u, byte_val));
            }
        }
    }

    {
        let mut lut_arr = lut_val.as_int_vec_mut()?;
        for (dst, &src) in lut_arr.iter_mut().zip(lut.iter()) {
            *dst = src;
        }
    }
    {
        let mut bct_data = bct_data_val.as_byte_vec_mut()?;
        for (idx, val) in writes {
            if let Some(s) = bct_data.get_mut(idx) {
                *s = val;
            }
        }
    }
    {
        let mut ir = this_ir.as_object_mut()?;
        ir.set_value("numSrcLUT", Value::Int(cur_num))?;
        ir.set_value("srcLUTtransIndex", Value::Int(cur_trans))?;
    }

    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/awt/image/ImageRepresentation.setICMpixels(IIII[I[BIILsun/awt/image/IntegerComponentRaster;)Z",
    Any
)]
pub fn set_icm_pixels<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ict_val = parameters.pop()?;
    let scansize = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let pix_val = parameters.pop()?;
    let lut_val = parameters.pop()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let _this = parameters.pop().ok();

    if ict_val.is_null() || pix_val.is_null() || lut_val.is_null() || w <= 0 || h <= 0 {
        return Ok(Some(Value::from(false)));
    }

    let (ict_data_val, data_offset, pixel_stride, scanline_stride) = {
        let ict = ict_val.as_object_ref()?;
        let data = ict.value("data")?;
        let offsets = ict.value("dataOffsets")?;
        let data_offset = if offsets.is_null() {
            0
        } else {
            offsets.as_int_vec_ref()?.first().copied().unwrap_or(0)
        };
        let ps = ict.value("pixelStride")?.as_i32()?;
        let ss = ict.value("scanlineStride")?.as_i32()?;
        (data, data_offset, ps, ss)
    };
    if ict_data_val.is_null() {
        return Ok(Some(Value::from(false)));
    }

    let lut: Vec<i32> = lut_val.as_int_vec_ref()?.to_vec();
    let pix: Vec<u8> = pix_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    let mut ict_data = ict_data_val.as_int_vec_mut()?;

    for row in 0..h {
        for col in 0..w {
            let src_off = off + row * scansize + col;
            let dst_off = data_offset + (y + row) * scanline_stride + (x + col) * pixel_stride;
            if let (Ok(si), Ok(di)) = (usize::try_from(src_off), usize::try_from(dst_off))
                && let Some(&p_idx) = pix.get(si)
                && let Some(&argb) = lut.get(usize::from(p_idx))
                && let Some(slot) = ict_data.get_mut(di)
            {
                *slot = argb;
            }
        }
    }
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(result, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_set_diff_icm_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = set_diff_icm(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    async fn test_set_icm_pixels_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = set_icm_pixels(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_set_diff_icm_and_set_icm_pixels_paths() -> Result<()> {
        use ristretto_classloader::{Object, Reference};
        use ristretto_types::VM;

        let (vm, thread) = crate::test::thread().await?;

        // Build ByteComponentRaster from a TYPE_BYTE_INDEXED BufferedImage and IntegerComponentRaster from TYPE_INT_ARGB.
        let byte_bi = vm
            .object(
                "java/awt/image/BufferedImage",
                "III",
                &[4, 2, 13].map(Value::Int),
            )
            .await?;
        let bct = byte_bi.as_object_ref()?.value("raster")?;
        let int_bi = vm
            .object(
                "java/awt/image/BufferedImage",
                "III",
                &[4, 2, 2].map(Value::Int),
            )
            .await?;
        let ict = int_bi.as_object_ref()?.value("raster")?;

        // Build a real ImageRepresentation object (bypassing constructor via Object::new).
        let ir_cls = vm.class("sun/awt/image/ImageRepresentation").await?;
        let ir_val = Value::new_object(
            vm.garbage_collector(),
            Reference::Object(Object::new(ir_cls)?),
        );

        // Build IndexColorModel with palette: [opaque red, opaque green, transparent, translucent, opaque blue].
        let icm_cls = vm.class("java/awt/image/IndexColorModel").await?;
        let mut icm_obj = Object::new(icm_cls)?;
        let icm_rgb = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![
                0xFF_FF_00_00u32.cast_signed(),
                0xFF_00_FF_00u32.cast_signed(),
                0x00_00_00_00i32,
                0x80_11_22_33u32.cast_signed(),
                0xFF_00_00_FFu32.cast_signed(),
            ]),
        );
        icm_obj.set_value("rgb", icm_rgb)?;
        let icm_val = Value::new_object(vm.garbage_collector(), Reference::Object(icm_obj));

        // 1. Success path: existing color, new opaque color, new transparent, repeat cached pixels.
        let lut_val = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0xFF_FF_00_00u32.cast_signed(), 0, 0, 0]),
        );
        let pix_ok = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0i8, 1, 2, 0, 1, 2, 4, 4]),
        );
        assert_eq!(
            set_diff_icm(
                thread.clone(),
                Parameters::new(vec![
                    ir_val.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(2),
                    lut_val.clone(),
                    Value::Int(-1),
                    Value::Int(1),
                    icm_val.clone(),
                    pix_ok,
                    Value::Int(0),
                    Value::Int(4),
                    bct.clone(),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::from(true))
        );
        assert_eq!(ir_val.as_object_ref()?.value("numSrcLUT")?.as_i32()?, 4);

        // 2. Translucent pixel in source ICM -> returns false.
        let pix_semi = Value::new_object(vm.garbage_collector(), Reference::from(vec![3i8]));
        assert_eq!(
            set_diff_icm(
                thread.clone(),
                Parameters::new(vec![
                    ir_val.clone(),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(1),
                    Value::Int(1),
                    lut_val.clone(),
                    Value::Int(2),
                    Value::Int(4),
                    icm_val.clone(),
                    pix_semi,
                    Value::Int(0),
                    Value::Int(1),
                    bct.clone(),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::from(false))
        );

        // 3. Full LUT overflow (opaque and transparent) -> returns false.
        let full_lut = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0xFF_11_11_11u32.cast_signed()]),
        );
        for p in [0i8, 2] {
            let pix_one = Value::new_object(vm.garbage_collector(), Reference::from(vec![p]));
            assert_eq!(
                set_diff_icm(
                    thread.clone(),
                    Parameters::new(vec![
                        ir_val.clone(),
                        Value::Int(0),
                        Value::Int(0),
                        Value::Int(1),
                        Value::Int(1),
                        full_lut.clone(),
                        Value::Int(-1),
                        Value::Int(1),
                        icm_val.clone(),
                        pix_one,
                        Value::Int(0),
                        Value::Int(1),
                        bct.clone(),
                        Value::Int(0),
                    ]),
                )?,
                Some(Value::from(false))
            );
        }

        // 4. setICMpixels into IntegerComponentRaster.
        let icm_pix = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0i8, 1, 0, 1, 1, 0, 1, 0]),
        );
        assert_eq!(
            set_icm_pixels(
                thread,
                Parameters::new(vec![
                    ir_val,
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(2),
                    lut_val,
                    icm_pix,
                    Value::Int(0),
                    Value::Int(4),
                    ict,
                ]),
            )?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
