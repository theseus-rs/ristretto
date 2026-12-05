use crate::sun::java2d::software::{SurfaceDesc, premultiply_argb};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// `sun.java2d.pipe.BufferedOpCodes.MASK_BLIT`.
const OP_MASK_BLIT: i32 = 33;

#[intrinsic_method(
    "sun/java2d/pipe/BufferedMaskBlit.enqueueTile(JILsun/java2d/SurfaceData;JI[BIIIIIIIII)I",
    Any
)]
pub fn enqueue_tile<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let maskscan = parameters.pop_int()?;
    let maskoff = parameters.pop_int()?;
    let _masklen = parameters.pop_int()?;
    let mask_val = parameters.pop()?;
    let _src_type = parameters.pop_int()?;
    let _p_src_ops = parameters.pop_long()?;
    let src_data = parameters.pop()?;
    let bpos = parameters.pop_int()?;
    let buf = parameters.pop_long()?;
    let _this = parameters.pop().ok();

    if buf == 0 || width <= 0 || height <= 0 {
        return Ok(Some(Value::Int(bpos)));
    }
    let vm = thread.vm()?;
    let Some(src_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &src_data)? else {
        return Ok(Some(Value::Int(bpos)));
    };
    let snap = src_desc.snapshot_argb()?;
    let mask_bytes: Option<Vec<u8>> = if mask_val.is_null() {
        None
    } else {
        let vec = mask_val.as_byte_vec_ref()?;
        Some(vec.iter().map(|&b| b.cast_unsigned()).collect())
    };

    let w_u = usize::try_from(width).unwrap_or(0);
    let h_u = usize::try_from(height).unwrap_or(0);
    let mut packet = Vec::with_capacity(20 + w_u * h_u * 4);
    for header_word in [OP_MASK_BLIT, dst_x, dst_y, width, height] {
        packet.extend_from_slice(&header_word.to_ne_bytes());
    }

    for row in 0..height {
        for col in 0..width {
            let argb = snap.get(src_x + col, src_y + row);
            let cov = match &mask_bytes {
                None => 255u32,
                Some(mask) => {
                    let idx = maskoff + row * maskscan + col;
                    usize::try_from(idx)
                        .ok()
                        .and_then(|i| mask.get(i).copied())
                        .map_or(255u32, u32::from)
                }
            };
            let masked_a = (((argb >> 24) & 0xFF) * cov + 127) / 255;
            let masked_argb = (masked_a << 24) | (argb & 0x00FF_FFFF);
            let pre = premultiply_argb(masked_argb);
            packet.extend_from_slice(&pre.to_ne_bytes());
        }
    }

    if let Some(addr) = buf.checked_add(i64::from(bpos)) {
        vm.native_memory().write_bytes(addr, &packet);
    }
    let new_pos = bpos.saturating_add(i32::try_from(packet.len()).unwrap_or(0));
    Ok(Some(Value::Int(new_pos)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mask_tile_encodes_cropped_premultiplied_pixels_and_strided_alpha() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let image = vm
            .object(
                "java/awt/image/BufferedImage",
                "III",
                &[3.into(), 2.into(), 2.into()],
            )
            .await?; // TYPE_INT_ARGB
        for (x, y, color) in [
            (1, 0, 0xffff_0000u32),
            (2, 0, 0xff00_ff00),
            (1, 1, 0x8000_00ff),
            (2, 1, 0xffff_ffff),
        ] {
            vm.invoke(
                "java/awt/image/BufferedImage",
                "setRGB(III)V",
                &[
                    image.clone(),
                    x.into(),
                    y.into(),
                    color.cast_signed().into(),
                ],
            )
            .await?;
        }
        let surface = vm
            .try_invoke(
                "sun/java2d/SurfaceData",
                "getPrimarySurfaceData(Ljava/awt/Image;)Lsun/java2d/SurfaceData;",
                &[image],
            )
            .await?;
        let mask = Value::try_new_object_async(
            vm.garbage_collector(),
            ristretto_classloader::Reference::from(vec![9i8, -1, -128, 42, 0, -1]),
        )
        .await?;
        let memory = vm.native_memory();
        let buffer = memory.allocate(44).expect("render buffer");
        memory.write_bytes(buffer, &[0x55; 44]);
        let end = enqueue_tile(
            thread,
            Parameters::new(vec![
                buffer.into(),
                4.into(),
                surface,
                0i64.into(),
                0.into(),
                mask,
                6.into(),
                1.into(),
                3.into(),
                1.into(),
                0.into(),
                7.into(),
                9.into(),
                2.into(),
                2.into(),
            ]),
        )?;
        assert_eq!(end, Some(Value::Int(40)));
        let words = [
            0x5555_5555u32,
            33,
            7,
            9,
            2,
            2,
            0xffff_0000,
            0x8000_8000,
            0,
            0xffff_ffff,
            0x5555_5555,
        ];
        let expected: Vec<_> = words.into_iter().flat_map(u32::to_ne_bytes).collect();
        assert_eq!(memory.read_bytes(buffer, 44), expected);
        memory.free(buffer);
        Ok(())
    }

    #[tokio::test]
    async fn test_enqueue_tile() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = enqueue_tile(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(4),
                Value::Object(None),
                Value::Long(0),
                Value::Int(0),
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
            ]),
        )?;
        assert_eq!(result, Some(Value::Int(4)));
        Ok(())
    }
}
