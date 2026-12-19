use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method(
    "sun/awt/windows/WDataTransferer.dragQueryFile([B)[Ljava/lang/String;",
    Any
)]
pub async fn drag_query_file<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes_val = parameters.pop()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let mut paths: Vec<String> = Vec::new();
    if !bytes_val.is_null() {
        let raw: Vec<u8> = bytes_val
            .as_byte_vec_ref()?
            .iter()
            .map(|&b| b.cast_unsigned())
            .collect();
        if raw.len() >= 20 {
            let p_files = u32::from_le_bytes([
                raw.first().copied().unwrap_or(20),
                raw.get(1).copied().unwrap_or(0),
                raw.get(2).copied().unwrap_or(0),
                raw.get(3).copied().unwrap_or(0),
            ]) as usize;
            let f_wide = u32::from_le_bytes([
                raw.get(16).copied().unwrap_or(0),
                raw.get(17).copied().unwrap_or(0),
                raw.get(18).copied().unwrap_or(0),
                raw.get(19).copied().unwrap_or(0),
            ]) != 0;
            if let Some(payload) = raw.get(p_files..) {
                if f_wide {
                    let mut cur = Vec::new();
                    for &[lo, hi] in payload.as_chunks::<2>().0 {
                        let u = u16::from_le_bytes([lo, hi]);
                        if u == 0 {
                            if cur.is_empty() {
                                break;
                            }
                            paths.push(String::from_utf16_lossy(&cur));
                            cur.clear();
                        } else {
                            cur.push(u);
                        }
                    }
                } else {
                    for part in payload.split(|&b| b == 0) {
                        if part.is_empty() {
                            break;
                        }
                        paths.push(String::from_utf8_lossy(part).into_owned());
                    }
                }
            }
        }
    }
    let mut elems = Vec::with_capacity(paths.len());
    for p in paths {
        elems.push(p.to_object(&thread).await?);
    }
    let str_arr_class = vm.class("[Ljava/lang/String;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((str_arr_class, elems))?,
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/awt/windows/WDataTransferer.getClipboardFormatName(J)Ljava/lang/String;",
    Any
)]
pub async fn get_clipboard_format_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let format = parameters.pop_long()?;
    let name = {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.clipboard.read().format_name(format)
    };
    if let Some(name) = name {
        Ok(Some(name.to_object(&thread).await?))
    } else {
        Ok(Some(Value::Object(None)))
    }
}

#[intrinsic_method(
    "sun/awt/windows/WDataTransferer.imageDataToPlatformImageBytes([BIIJ)[B",
    Any
)]
pub async fn image_data_to_platform_image_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _format = parameters.pop_long()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let image_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    if image_data.is_null() || width <= 0 || height <= 0 {
        return Ok(Some(Value::Object(None)));
    }
    let src: Vec<u8> = image_data
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    // Construct standard 40-byte BITMAPINFOHEADER + 24-bit BGR pixel payload (CF_DIB)
    let mut dib = Vec::with_capacity(40 + src.len());
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&width.to_le_bytes()); // biWidth
    dib.extend_from_slice(&height.to_le_bytes()); // biHeight
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&24u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&u32::try_from(src.len()).unwrap_or(0).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&src);
    let signed: Vec<i8> = dib.into_iter().map(u8::cast_signed).collect();
    let vm = thread.vm()?;
    let arr = Value::try_new_object_async(vm.garbage_collector(), Reference::from(signed)).await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/awt/windows/WDataTransferer.platformImageBytesToImageData([BJ)[I",
    Any
)]
pub async fn platform_image_bytes_to_image_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _format = parameters.pop_long()?;
    let bytes_val = parameters.pop()?;
    let _this = parameters.pop().ok();
    if bytes_val.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let raw: Vec<u8> = bytes_val
        .as_byte_vec_ref()?
        .iter()
        .map(|&b| b.cast_unsigned())
        .collect();
    if raw.len() < 40 {
        return Ok(Some(Value::Object(None)));
    }
    let width = i32::from_le_bytes([
        raw.get(4).copied().unwrap_or(0),
        raw.get(5).copied().unwrap_or(0),
        raw.get(6).copied().unwrap_or(0),
        raw.get(7).copied().unwrap_or(0),
    ]);
    let height = i32::from_le_bytes([
        raw.get(8).copied().unwrap_or(0),
        raw.get(9).copied().unwrap_or(0),
        raw.get(10).copied().unwrap_or(0),
        raw.get(11).copied().unwrap_or(0),
    ])
    .abs();
    let bpp = u16::from_le_bytes([
        raw.get(14).copied().unwrap_or(24),
        raw.get(15).copied().unwrap_or(0),
    ]);
    if width <= 0 || height <= 0 || (bpp != 24 && bpp != 32) {
        return Ok(Some(Value::Object(None)));
    }
    let uw = usize::try_from(width).unwrap_or(0);
    let uh = usize::try_from(height).unwrap_or(0);
    let bytes_per_px = usize::from(bpp / 8);
    let row_stride = (uw * bytes_per_px + 3) & !3;
    // OpenJDK WDataTransferer expects [pixels..., width, height] (trailing 2 ints!)
    let mut out = vec![0i32; uw.saturating_mul(uh).saturating_add(2)];
    if let Some(pixel_bytes) = raw.get(40..) {
        for row in 0..uh {
            let src_row = (uh - 1 - row) * row_stride;
            for col in 0..uw {
                let off = src_row + col * bytes_per_px;
                let blue = u32::from(pixel_bytes.get(off).copied().unwrap_or(0));
                let green = u32::from(pixel_bytes.get(off + 1).copied().unwrap_or(0));
                let red = u32::from(pixel_bytes.get(off + 2).copied().unwrap_or(0));
                let alpha = if bytes_per_px == 4 {
                    u32::from(pixel_bytes.get(off + 3).copied().unwrap_or(255))
                } else {
                    255
                };
                if let Some(slot) = out.get_mut(row * uw + col) {
                    *slot = ((alpha << 24) | (red << 16) | (green << 8) | blue).cast_signed();
                }
            }
        }
    }
    let len = out.len();
    if let Some(slot) = out.get_mut(len - 2) {
        *slot = width;
    }
    if let Some(slot) = out.get_mut(len - 1) {
        *slot = height;
    }
    let vm = thread.vm()?;
    let arr = Value::try_new_object_async(vm.garbage_collector(), Reference::from(out)).await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/awt/windows/WDataTransferer.registerClipboardFormat(Ljava/lang/String;)J",
    Any
)]
pub fn register_clipboard_format<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name_val = parameters.pop()?;
    if name_val.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let name = name_val.as_string()?;
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let id = win_state.clipboard.write().register_format(&name);
    Ok(Some(Value::Long(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdatatransferer_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let fmt_name = "HTML Format".to_object(&thread).await?;
        let id = register_clipboard_format(thread.clone(), Parameters::new(vec![fmt_name]))?
            .expect("format id")
            .as_i64()?;
        assert!(id >= 0xC000);
        let resolved =
            get_clipboard_format_name(thread.clone(), Parameters::new(vec![Value::Long(id)]))
                .await?
                .expect("resolved name")
                .as_string()?;
        assert_eq!(resolved, "HTML Format");
        assert!(
            drag_query_file(thread.clone(), Parameters::new(vec![Value::Object(None)]))
                .await?
                .is_some()
        );
        assert_eq!(
            image_data_to_platform_image_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Long(8),
                ]),
            )
            .await?,
            Some(Value::Object(None))
        );
        assert_eq!(
            platform_image_bytes_to_image_data(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Long(8)]),
            )
            .await?,
            Some(Value::Object(None))
        );
        Ok(())
    }
}
