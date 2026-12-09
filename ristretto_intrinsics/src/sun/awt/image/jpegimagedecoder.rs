use libjpeg_turbo_rs::{Decoder, PixelFormat, probe};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/awt/image/JPEGImageDecoder.initIDs(Ljava/lang/Class;)V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[expect(clippy::too_many_lines)]
#[intrinsic_method(
    "sun/awt/image/JPEGImageDecoder.readImage(Ljava/io/InputStream;[B)V",
    Any
)]
pub async fn read_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buf_val = parameters.pop()?;
    let in_stream = parameters.pop()?;
    let Ok(this_dec) = parameters.pop() else {
        return Ok(None);
    };
    if this_dec.is_null() || in_stream.is_null() || buf_val.is_null() {
        return Ok(None);
    }

    // Drain InputStream into a contiguous buffer via InputStream.read(byte[]).
    let stream_class = in_stream.as_object_ref()?.class().clone();
    let read_resolved = stream_class.resolve_method("read", "([B)I")?;
    let read_method = stream_class.select_concrete_method(&read_resolved)?;
    let mut jpeg_bytes = Vec::new();
    loop {
        let Some(read_val) = thread
            .execute(
                &read_method.declaring_class,
                &read_method.method,
                &[in_stream.clone(), buf_val.clone()],
            )
            .await?
        else {
            break;
        };
        let n = read_val.as_i32().unwrap_or(-1);
        if n <= 0 {
            break;
        }
        let count = usize::try_from(n).unwrap_or(0);
        let chunk = buf_val.as_byte_vec_ref()?;
        for &b in chunk.iter().take(count) {
            jpeg_bytes.push(b.cast_unsigned());
        }
    }

    let dec_class = this_dec.as_object_ref()?.class().clone();
    let info = match probe(&jpeg_bytes) {
        Ok(i) => i,
        Err(err) => {
            let error_resolved = dec_class.resolve_method("error", "(Ljava/lang/String;)V")?;
            let msg = err.to_string().to_object(&thread).await?;
            thread
                .execute(
                    &error_resolved.declaring_class,
                    &error_resolved.method,
                    &[msg],
                )
                .await?;
            return Ok(None);
        }
    };

    let is_gray = info.components == 1;
    let target_format = if is_gray {
        PixelFormat::Grayscale
    } else {
        PixelFormat::Rgb
    };
    let decoded = match Decoder::decode_to(&jpeg_bytes, target_format) {
        Ok(img) => img,
        Err(err) => {
            let error_resolved = dec_class.resolve_method("error", "(Ljava/lang/String;)V")?;
            let msg = err.to_string().to_object(&thread).await?;
            thread
                .execute(
                    &error_resolved.declaring_class,
                    &error_resolved.method,
                    &[msg],
                )
                .await?;
            return Ok(None);
        }
    };

    let width = i32::try_from(decoded.width).unwrap_or(0);
    let height = i32::try_from(decoded.height).unwrap_or(0);
    let send_header_resolved = dec_class.resolve_method("sendHeaderInfo", "(IIZZZ)Z")?;
    let send_header = dec_class.select_concrete_method(&send_header_resolved)?;
    let cont = thread
        .execute(
            &send_header.declaring_class,
            &send_header.method,
            &[
                this_dec.clone(),
                Value::Int(width),
                Value::Int(height),
                Value::from(is_gray),
                Value::from(false),
                Value::from(false),
            ],
        )
        .await?;
    if !cont.and_then(|v| v.as_bool().ok()).unwrap_or(false) {
        return Ok(None);
    }

    let vm = thread.vm()?;
    if is_gray {
        let send_pixels_resolved = dec_class.resolve_method("sendPixels", "([BI)Z")?;
        let send_pixels = dec_class.select_concrete_method(&send_pixels_resolved)?;
        let row_val = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![0i8; decoded.width]),
        )
        .await?;
        for y in 0..decoded.height {
            let row_start = y * decoded.width;
            {
                let mut row_arr = row_val.as_byte_vec_mut()?;
                for (dst, &src) in row_arr
                    .iter_mut()
                    .zip(decoded.data.get(row_start..).unwrap_or_default().iter())
                {
                    *dst = src.cast_signed();
                }
            }
            let yi = i32::try_from(y).unwrap_or(0);
            let keep = thread
                .execute(
                    &send_pixels.declaring_class,
                    &send_pixels.method,
                    &[this_dec.clone(), row_val.clone(), Value::Int(yi)],
                )
                .await?;
            if !keep.and_then(|v| v.as_bool().ok()).unwrap_or(false) {
                break;
            }
        }
    } else {
        let send_pixels_resolved = dec_class.resolve_method("sendPixels", "([II)Z")?;
        let send_pixels = dec_class.select_concrete_method(&send_pixels_resolved)?;
        let row_val = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![0i32; decoded.width]),
        )
        .await?;
        let row_stride = decoded.width * 3;
        for y in 0..decoded.height {
            let row_start = y * row_stride;
            let row_slice = decoded
                .data
                .get(row_start..row_start + row_stride)
                .unwrap_or_default();
            {
                let mut row_arr = row_val.as_int_vec_mut()?;
                for (dst, &[r, g, b]) in row_arr.iter_mut().zip(row_slice.as_chunks::<3>().0) {
                    let r = u32::from(r);
                    let g = u32::from(g);
                    let b = u32::from(b);
                    *dst = (0xFF00_0000 | (r << 16) | (g << 8) | b).cast_signed();
                }
            }
            let yi = i32::try_from(y).unwrap_or(0);
            let keep = thread
                .execute(
                    &send_pixels.declaring_class,
                    &send_pixels.method,
                    &[this_dec.clone(), row_val.clone(), Value::Int(yi)],
                )
                .await?;
            if !keep.and_then(|v| v.as_bool().ok()).unwrap_or(false) {
                break;
            }
        }
    }

    Ok(None)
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
    async fn test_read_image_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = read_image(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .await?;
        assert_eq!(result, None);
        Ok(())
    }
}
