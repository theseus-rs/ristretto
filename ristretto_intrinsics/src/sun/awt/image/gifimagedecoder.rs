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
}
