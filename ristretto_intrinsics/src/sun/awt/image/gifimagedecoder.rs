use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Class, Method, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/awt/image/GifImageDecoder.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

async fn read_gif_subblock<T: Thread + 'static>(
    thread: &Arc<T>,
    class: &Arc<Class>,
    read_bytes: &Arc<Method>,
    this_dec: &Value,
    blockh: &Value,
) -> Result<Option<Vec<u8>>> {
    let Some(res) = thread
        .execute(
            class,
            read_bytes,
            &[
                this_dec.clone(),
                blockh.clone(),
                Value::Int(0),
                Value::Int(1),
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    if res.as_i32().unwrap_or(-1) != 0 {
        return Ok(None);
    }
    let count = {
        let arr = blockh.as_byte_vec_ref()?;
        usize::from(arr.first().copied().unwrap_or(0).cast_unsigned())
    };
    if count == 0 {
        return Ok(Some(Vec::new()));
    }
    let count_i32 = i32::try_from(count).unwrap_or(0);
    let Some(res) = thread
        .execute(
            class,
            read_bytes,
            &[
                this_dec.clone(),
                blockh.clone(),
                Value::Int(0),
                Value::Int(count_i32),
            ],
        )
        .await?
    else {
        return Ok(None);
    };
    if res.as_i32().unwrap_or(-1) != 0 {
        return Ok(None);
    }
    let arr = blockh.as_byte_vec_ref()?;
    let bytes: Vec<u8> = arr
        .get(..count)
        .unwrap_or_default()
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    Ok(Some(bytes))
}

#[expect(clippy::too_many_lines)]
#[intrinsic_method(
    "sun/awt/image/GifImageDecoder.parseImage(IIIIZI[B[BLjava/awt/image/IndexColorModel;)Z",
    Any
)]
pub async fn parse_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    const PASS_START: [i32; 4] = [0, 4, 2, 1];
    const PASS_INC: [i32; 4] = [8, 8, 4, 2];

    let cmh = parameters.pop()?;
    let raslineh = parameters.pop()?;
    let blockh = parameters.pop()?;
    let init_code_size = parameters.pop_int()?;
    let interlace = parameters.pop_bool()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let top_y = parameters.pop_int()?;
    let left_x = parameters.pop_int()?;
    let Ok(this_dec) = parameters.pop() else {
        return Ok(Some(Value::from(false)));
    };

    if this_dec.is_null()
        || blockh.is_null()
        || raslineh.is_null()
        || width <= 0
        || height <= 0
        || !(2..=11).contains(&init_code_size)
    {
        return Ok(Some(Value::from(false)));
    }

    let class = this_dec.as_object_ref()?.class().clone();
    let read_bytes = class.try_get_method("readBytes", "([BII)I")?;
    let send_pixels = class.try_get_method("sendPixels", "(IIII[BLjava/awt/image/ColorModel;)I")?;

    let init_cs = u32::try_from(init_code_size).unwrap_or(2);
    let clear_code: u32 = 1u32 << init_cs;
    let eoi_code: u32 = clear_code + 1;

    let mut code_size: u32 = init_cs + 1;
    let mut code_mask: u32 = (1u32 << code_size) - 1;
    let mut free_code: u32 = clear_code + 2;
    let mut max_code: u32 = 1u32 << code_size;
    let mut old_code: i32 = -1;
    let mut first_char: u8 = 0;

    let mut prefix = vec![0u16; 4096];
    let mut suffix = vec![0u8; 4096];
    let mut out_stack = vec![0u8; 4097];

    let mut bit_buf: u32 = 0;
    let mut bit_count: u32 = 0;
    let mut block: Vec<u8> = Vec::new();
    let mut block_pos: usize = 0;
    let mut saw_terminator = false;

    let width_u = usize::try_from(width).unwrap_or(0);
    let mut row_buf = vec![0i8; width_u];
    let mut x = 0usize;
    let mut y = 0i32;
    let mut pass = 0usize;

    'decode: loop {
        while bit_count < code_size {
            if block_pos >= block.len() {
                let Some(next_block) =
                    read_gif_subblock(&thread, &class, &read_bytes, &this_dec, &blockh).await?
                else {
                    saw_terminator = true;
                    break 'decode;
                };
                if next_block.is_empty() {
                    saw_terminator = true;
                    break 'decode;
                }
                block = next_block;
                block_pos = 0;
            }
            let byte = u32::from(block.get(block_pos).copied().unwrap_or(0));
            block_pos += 1;
            bit_buf |= byte << bit_count;
            bit_count += 8;
        }

        let code = bit_buf & code_mask;
        bit_buf >>= code_size;
        bit_count -= code_size;

        if code == clear_code {
            code_size = init_cs + 1;
            code_mask = (1u32 << code_size) - 1;
            free_code = clear_code + 2;
            max_code = 1u32 << code_size;
            old_code = -1;
            continue;
        }
        if code == eoi_code {
            break;
        }
        if old_code < 0 {
            if code >= clear_code {
                break;
            }
            let byte = u8::try_from(code & 0xFF).unwrap_or(0);
            first_char = byte;
            old_code = i32::try_from(code).unwrap_or(0);
            if let Some(slot) = row_buf.get_mut(x) {
                *slot = byte.cast_signed();
            }
            x += 1;
        } else {
            let mut cur_code = code;
            let mut sp = 0usize;
            if cur_code >= free_code {
                if cur_code > free_code {
                    break;
                }
                if let Some(slot) = out_stack.get_mut(sp) {
                    *slot = first_char;
                }
                sp += 1;
                cur_code = u32::try_from(old_code).unwrap_or(0);
            }
            while cur_code >= clear_code {
                let ci = usize::try_from(cur_code).unwrap_or(0);
                if ci >= 4096 || sp >= out_stack.len() {
                    break 'decode;
                }
                if let Some(slot) = out_stack.get_mut(sp) {
                    *slot = suffix.get(ci).copied().unwrap_or(0);
                }
                sp += 1;
                cur_code = u32::from(prefix.get(ci).copied().unwrap_or(0));
            }
            first_char = u8::try_from(cur_code & 0xFF).unwrap_or(0);
            if sp < out_stack.len()
                && let Some(slot) = out_stack.get_mut(sp)
            {
                *slot = first_char;
                sp += 1;
            }

            if free_code < 4096 {
                let fi = usize::try_from(free_code).unwrap_or(0);
                if let Some(p) = prefix.get_mut(fi) {
                    *p = u16::try_from(old_code).unwrap_or(0);
                }
                if let Some(s) = suffix.get_mut(fi) {
                    *s = first_char;
                }
                free_code += 1;
                if free_code >= max_code && code_size < 12 {
                    code_size += 1;
                    code_mask = (1u32 << code_size) - 1;
                    max_code = 1u32 << code_size;
                }
            }
            old_code = i32::try_from(code).unwrap_or(0);

            while sp > 0 {
                sp -= 1;
                let px = out_stack.get(sp).copied().unwrap_or(0);
                if let Some(slot) = row_buf.get_mut(x) {
                    *slot = px.cast_signed();
                }
                x += 1;
                if x == width_u {
                    {
                        let mut ras = raslineh.as_byte_vec_mut()?;
                        for (dst, &src) in ras.iter_mut().zip(row_buf.iter()) {
                            *dst = src;
                        }
                    }
                    let send_res = thread
                        .execute(
                            &class,
                            &send_pixels,
                            &[
                                this_dec.clone(),
                                Value::Int(left_x),
                                Value::Int(top_y + y),
                                Value::Int(width),
                                Value::Int(1),
                                raslineh.clone(),
                                cmh.clone(),
                            ],
                        )
                        .await?;
                    if send_res.and_then(|v| v.as_i32().ok()).unwrap_or(0) <= 0 {
                        return Ok(Some(Value::from(false)));
                    }
                    x = 0;
                    if interlace {
                        y += PASS_INC.get(pass).copied().unwrap_or(1);
                        while y >= height {
                            pass += 1;
                            if pass >= 4 {
                                break 'decode;
                            }
                            y = PASS_START.get(pass).copied().unwrap_or(height);
                        }
                    } else {
                        y += 1;
                        if y >= height {
                            break 'decode;
                        }
                    }
                }
            }
        }

        if x == width_u {
            {
                let mut ras = raslineh.as_byte_vec_mut()?;
                for (dst, &src) in ras.iter_mut().zip(row_buf.iter()) {
                    *dst = src;
                }
            }
            let send_res = thread
                .execute(
                    &class,
                    &send_pixels,
                    &[
                        this_dec.clone(),
                        Value::Int(left_x),
                        Value::Int(top_y + y),
                        Value::Int(width),
                        Value::Int(1),
                        raslineh.clone(),
                        cmh.clone(),
                    ],
                )
                .await?;
            if send_res.and_then(|v| v.as_i32().ok()).unwrap_or(0) <= 0 {
                return Ok(Some(Value::from(false)));
            }
            x = 0;
            if interlace {
                y += PASS_INC.get(pass).copied().unwrap_or(1);
                while y >= height {
                    pass += 1;
                    if pass >= 4 {
                        break 'decode;
                    }
                    y = PASS_START.get(pass).copied().unwrap_or(height);
                }
            } else {
                y += 1;
                if y >= height {
                    break 'decode;
                }
            }
        }
    }

    // Drain any remaining sub-blocks up to the 0x00 block terminator.
    if !saw_terminator {
        while let Some(rem) =
            read_gif_subblock(&thread, &class, &read_bytes, &this_dec, &blockh).await?
        {
            if rem.is_empty() {
                break;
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
    async fn test_parse_image_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = parse_image(
            thread,
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::from(false),
                Value::Int(0),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )
        .await?;
        assert_eq!(result, Some(Value::from(false)));
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_parse_image_lzw_paths() -> Result<()> {
        use ristretto_classloader::Reference;
        use ristretto_types::VM;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Build an IndexColorModel (2 entries: black & white)
        let cmap =
            Value::try_new_object_async(gc, Reference::from(vec![0i8, 0, 0, -1, -1, -1])).await?;
        let cm = thread
            .object(
                "java/awt/image/IndexColorModel",
                "II[BIZ",
                &[
                    Value::Int(1),
                    Value::Int(2),
                    cmap,
                    Value::Int(0),
                    Value::from(false),
                ],
            )
            .await?;

        // Helper to create a GifImageDecoder with an attached consumer (PixelGrabber) or without
        let make_decoder = |lzw_bytes: Vec<u8>, with_consumer: bool, w: i32, h: i32| {
            let thread = thread.clone();
            async move {
                let signed: Vec<i8> = lzw_bytes.into_iter().map(u8::cast_signed).collect();
                let data_arr = Value::try_new_object_async(gc, Reference::from(signed)).await?;
                let src = thread
                    .object(
                        "sun/awt/image/ByteArrayImageSource",
                        "[B",
                        std::slice::from_ref(&data_arr),
                    )
                    .await?;
                let bais = thread
                    .object("java/io/ByteArrayInputStream", "[B", &[data_arr])
                    .await?;
                let dec = thread
                    .object(
                        "sun/awt/image/GifImageDecoder",
                        "Lsun/awt/image/InputStreamImageSource;Ljava/io/InputStream;",
                        &[src.clone(), bais],
                    )
                    .await?;
                if with_consumer {
                    let pixels = Value::try_new_object_async(
                        gc,
                        Reference::from(vec![0i32; usize::try_from((w * h).max(1)).unwrap_or(1)]),
                    )
                    .await?;
                    let pg = thread
                        .object(
                            "java/awt/image/PixelGrabber",
                            "Ljava/awt/image/ImageProducer;IIII[III",
                            &[
                                src.clone(),
                                Value::Int(0),
                                Value::Int(0),
                                Value::Int(w),
                                Value::Int(h),
                                pixels,
                                Value::Int(0),
                                Value::Int(w),
                            ],
                        )
                        .await?;
                    let queue = thread
                        .object(
                            "sun/awt/image/ImageConsumerQueue",
                            "Lsun/awt/image/InputStreamImageSource;Ljava/awt/image/ImageConsumer;",
                            &[src, pg],
                        )
                        .await?;
                    dec.as_object_mut()?.set_value("queue", queue)?;
                }
                Ok::<Value, ristretto_types::Error>(dec)
            }
        };

        let blockh = Value::try_new_object_async(gc, Reference::from(vec![0i8; 256])).await?;
        let raslineh = Value::try_new_object_async(gc, Reference::from(vec![0i8; 8])).await?;

        // 1. Invalid init_code_size (1) -> returns false (line 108)
        let dec0 = make_decoder(vec![0], false, 1, 1).await?;
        let res = parse_image(
            thread.clone(),
            Parameters::new(vec![
                dec0,
                Value::Int(0),
                Value::Int(0),
                Value::Int(1),
                Value::Int(1),
                Value::from(false),
                Value::Int(1),
                blockh.clone(),
                raslineh.clone(),
                cm.clone(),
            ]),
        )
        .await?;
        assert_eq!(res, Some(Value::from(false)));

        // Helper to pack LZW codes (LSB-first) into GIF sub-blocks with optional terminator
        let pack_subblock = |codes: &[(u32, u32)], trailing_subblock: bool| -> Vec<u8> {
            let mut bits: u64 = 0;
            let mut nbits: u32 = 0;
            let mut payload = Vec::new();
            for &(code, width) in codes {
                bits |= u64::from(code) << nbits;
                nbits += width;
                while nbits >= 8 {
                    payload.push(u8::try_from(bits & 0xFF).unwrap_or(0));
                    bits >>= 8;
                    nbits -= 8;
                }
            }
            if nbits > 0 {
                payload.push(u8::try_from(bits & 0xFF).unwrap_or(0));
            }
            let mut out = Vec::new();
            out.push(u8::try_from(payload.len()).unwrap_or(0));
            out.extend_from_slice(&payload);
            if trailing_subblock {
                out.push(1);
                out.push(0);
            }
            out.push(0);
            out
        };

        // 2. Non-interlaced 1x2 image (width == 1 triggers lines 291-332 after first code!),
        //    plus trailing sub-block to cover draining loop (lines 340-344).
        //    init_code_size=2 -> clear=4, eoi=5, code_size=3. Codes: 4, 0, 1, 5.
        let lzw_1x2 = pack_subblock(&[(4, 3), (0, 3), (1, 3), (5, 3)], true);
        let dec1 = make_decoder(lzw_1x2, true, 1, 2).await?;
        let res1 = parse_image(
            thread.clone(),
            Parameters::new(vec![
                dec1,
                Value::Int(0),
                Value::Int(0),
                Value::Int(1),
                Value::Int(2),
                Value::from(false),
                Value::Int(2),
                blockh.clone(),
                raslineh.clone(),
                cm.clone(),
            ]),
        )
        .await?;
        assert_eq!(res1, Some(Value::from(true)));

        // 3. Interlaced 1x9 image (width == 1, height == 9 -> exercises all 4 interlace passes
        //    at lines 317-325, plus KwKwK cur_code==free_code and code_size bump!)
        let lzw_1x9 = pack_subblock(
            &[
                (4, 3),
                (0, 3),
                (6, 3), // KwKwK (cur_code == free_code == 6 -> 2 pixels)
                (7, 3), // KwKwK (cur_code == free_code == 7 -> 3 pixels, bumps code_size to 4)
                (0, 4),
                (1, 4),
                (0, 4),
                (1, 4),
                (5, 4),
            ],
            false,
        );
        let dec2 = make_decoder(lzw_1x9, true, 1, 9).await?;
        let res2 = parse_image(
            thread.clone(),
            Parameters::new(vec![
                dec2,
                Value::Int(0),
                Value::Int(0),
                Value::Int(1),
                Value::Int(9),
                Value::from(true),
                Value::Int(2),
                blockh.clone(),
                raslineh.clone(),
                cm.clone(),
            ]),
        )
        .await?;
        assert_eq!(res2, Some(Value::from(true)));

        // 4. EOI immediately after clear (line 177), invalid first code >= clear (line 181),
        //    cur_code > free_code (line 195), empty 0-length terminator (lines 152-153),
        //    and truncated EOF in read_gif_subblock (lines 38, 64, 148-149).
        for data in [
            pack_subblock(&[(4, 3), (5, 3)], false),         // EOI
            pack_subblock(&[(4, 3), (6, 3)], false),         // first code >= clear
            pack_subblock(&[(4, 3), (0, 3), (7, 3)], false), // cur_code > free_code
            vec![0u8],                                       // 0-length terminator
            vec![],                                          // EOF reading block length
            vec![5u8, 1, 2],                                 // EOF reading block payload
        ] {
            let dec = make_decoder(data, true, 2, 2).await?;
            let _ = parse_image(
                thread.clone(),
                Parameters::new(vec![
                    dec,
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(2),
                    Value::Int(2),
                    Value::from(false),
                    Value::Int(2),
                    blockh.clone(),
                    raslineh.clone(),
                    cm.clone(),
                ]),
            )
            .await?;
        }

        // 5. Aborted decoder without consumer -> covers sendPixels early return (lines 269 & 314)
        for (w, codes) in [
            (1, vec![(4, 3), (0, 3), (5, 3)]),
            (2, vec![(4, 3), (0, 3), (1, 3), (5, 3)]),
        ] {
            let dec = make_decoder(pack_subblock(&codes, false), false, w, 2).await?;
            let _ = dec.as_object_mut()?.set_value("aborted", Value::from(true));
            let r = parse_image(
                thread.clone(),
                Parameters::new(vec![
                    dec,
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(w),
                    Value::Int(2),
                    Value::from(false),
                    Value::Int(2),
                    blockh.clone(),
                    raslineh.clone(),
                    cm.clone(),
                ]),
            )
            .await?;
            assert!(r.is_some());
        }
        Ok(())
    }
}
