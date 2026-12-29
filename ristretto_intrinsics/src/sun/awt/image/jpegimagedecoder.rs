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

    #[tokio::test]
    async fn test_read_image_gray_rgb_and_errors() -> Result<()> {
        use libjpeg_turbo_rs::{Subsampling, compress};

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        let gray_jpeg = compress(
            &[128u8; 8 * 4],
            8,
            4,
            PixelFormat::Grayscale,
            85,
            Subsampling::S444,
        )
        .expect("gray jpeg");
        let rgb_jpeg = compress(
            &[128u8; 8 * 4 * 3],
            8,
            4,
            PixelFormat::Rgb,
            85,
            Subsampling::S444,
        )
        .expect("rgb jpeg");
        // Header-valid JPEG truncated before scan completes -> probe succeeds, decode fails
        let mut truncated_jpeg = gray_jpeg.clone();
        truncated_jpeg.truncate(gray_jpeg.len() / 2);

        let buf = Value::try_new_object_async(gc, Reference::from(vec![0i8; 256])).await?;

        // Null receiver/stream/buf check (line 31)
        let bais_empty = thread
            .object(
                "java/io/ByteArrayInputStream",
                "[B",
                &[Value::try_new_object_async(gc, Reference::from(vec![0i8; 4])).await?],
            )
            .await?;
        assert_eq!(
            read_image(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), bais_empty, buf.clone()]),
            )
            .await?,
            None
        );

        // Helper to invoke read_image on a real JPEGImageDecoder
        let run_case = |bytes: Vec<u8>, with_consumer: bool| {
            let thread = thread.clone();
            let buf = buf.clone();
            async move {
                let signed: Vec<i8> = bytes.into_iter().map(u8::cast_signed).collect();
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
                        "sun/awt/image/JPEGImageDecoder",
                        "Lsun/awt/image/InputStreamImageSource;Ljava/io/InputStream;",
                        &[src.clone(), bais.clone()],
                    )
                    .await?;
                if with_consumer {
                    let pixels =
                        Value::try_new_object_async(gc, Reference::from(vec![0i32; 32])).await?;
                    let pg = thread
                        .object(
                            "java/awt/image/PixelGrabber",
                            "Ljava/awt/image/ImageProducer;IIII[III",
                            &[
                                src.clone(),
                                Value::Int(0),
                                Value::Int(0),
                                Value::Int(8),
                                Value::Int(4),
                                pixels,
                                Value::Int(0),
                                Value::Int(8),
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
                read_image(thread, Parameters::new(vec![dec, bais, buf])).await
            }
        };

        // 1. Corrupt bytes -> probe fails -> calls error() (lines 65-74)
        let _ = run_case(b"not a jpeg".to_vec(), false).await;
        // 2. Truncated JPEG -> probe succeeds, decode_to fails -> calls error() (lines 87-96)
        let _ = run_case(truncated_jpeg, false).await;
        // 3. Valid grayscale JPEG without consumer -> sendHeaderInfo returns false (line 119)
        assert_eq!(run_case(gray_jpeg.clone(), false).await?, None);
        // 4. Valid grayscale JPEG with consumer -> full grayscale pixel loop (lines 80, 124-153)
        assert_eq!(run_case(gray_jpeg, true).await?, None);
        // 5. Valid RGB JPEG with consumer -> full RGB pixel loop
        assert_eq!(run_case(rgb_jpeg, true).await?, None);
        Ok(())
    }
}
