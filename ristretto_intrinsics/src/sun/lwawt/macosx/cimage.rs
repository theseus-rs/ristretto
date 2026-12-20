use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, NsImageRecord};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::io::Write;
use std::sync::Arc;

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, tag: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(0);
    out.extend_from_slice(&len.to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&tag);
    out.extend_from_slice(data);
    let crc = crc32(out.get(start..).unwrap_or_default());
    out.extend_from_slice(&crc.to_be_bytes());
}

fn encode_argb_as_png(pixels: &[u32], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    push_png_chunk(&mut out, *b"IHDR", &ihdr);

    let mut raw = Vec::with_capacity((height as usize) * (1 + (width as usize) * 4));
    for row in 0..(height as usize) {
        raw.push(0); // filter type None
        for col in 0..(width as usize) {
            let px = pixels
                .get(row * (width as usize) + col)
                .copied()
                .unwrap_or(0);
            raw.push(((px >> 16) & 0xFF) as u8);
            raw.push(((px >> 8) & 0xFF) as u8);
            raw.push((px & 0xFF) as u8);
            raw.push(((px >> 24) & 0xFF) as u8);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    let _ = encoder.write_all(&raw);
    let idat = encoder.finish().unwrap_or_default();
    push_png_chunk(&mut out, *b"IDAT", &idat);
    push_png_chunk(&mut out, *b"IEND", &[]);
    out
}

fn create_placeholder_icon<V: VM + ?Sized>(
    vm: &V,
    width: u32,
    height: u32,
    fill: u32,
) -> Result<i64> {
    let awt = AwtDisplayState::for_vm(vm)?;
    let mac = MacOsAwtState::for_vm(vm)?;
    let handle = awt.next_handle();
    let w = width.max(1);
    let h = height.max(1);
    let mut pixels = vec![0u32; (w as usize).saturating_mul(h as usize)];
    for row in 1..(h.saturating_sub(1) as usize) {
        for col in 1..(w.saturating_sub(1) as usize) {
            let is_border =
                row == 1 || row + 2 == (h as usize) || col == 1 || col + 2 == (w as usize);
            if let Some(slot) = pixels.get_mut(row * (w as usize) + col) {
                *slot = if is_border { 0xFF_60_70_80 } else { fill };
            }
        }
    }
    mac.images.write().insert(
        handle,
        NsImageRecord {
            width: w,
            height: h,
            logical_width: f64::from(w),
            logical_height: f64::from(h),
            pixels,
        },
    );
    Ok(handle)
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeCopyNSImageIntoArray(J[IIIII)V", Any)]
pub fn native_copy_ns_image_into_array<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dh = parameters.pop_int()?;
    let dw = parameters.pop_int()?;
    let _sh = parameters.pop_int()?;
    let _sw = parameters.pop_int()?;
    let buffer = parameters.pop()?;
    let image = parameters.pop_long()?;
    if buffer.is_null() || dw <= 0 || dh <= 0 || image == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) else {
        return Ok(None);
    };
    let Some(img) = mac.images.read().get(&image).cloned() else {
        return Ok(None);
    };
    let dst_width = usize::try_from(dw).unwrap_or(0);
    let dst_height = usize::try_from(dh).unwrap_or(0);
    let src_width = (img.width as usize).max(1);
    let src_height = (img.height as usize).max(1);
    let mut dst = buffer.as_int_vec_mut()?;
    for row in 0..dst_height {
        let sy = (row * src_height / dst_height).min(src_height - 1);
        for col in 0..dst_width {
            let sx = (col * src_width / dst_width).min(src_width - 1);
            if let (Some(&px), Some(slot)) = (
                img.pixels.get(sy * src_width + sx),
                dst.get_mut(row * dst_width + col),
            ) {
                *slot = px.cast_signed();
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeCreateNSImageFromArray([III)J", Any)]
pub fn native_create_ns_image_from_array<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let buffer = parameters.pop()?;
    if buffer.is_null() || w <= 0 || h <= 0 {
        return Ok(Some(Value::Long(0)));
    }
    let wu = u32::try_from(w).unwrap_or(1);
    let hu = u32::try_from(h).unwrap_or(1);
    let src = buffer.as_int_vec_ref()?;
    let count = (wu as usize).saturating_mul(hu as usize);
    let mut pixels = vec![0u32; count];
    for (slot, &px) in pixels.iter_mut().zip(src.iter()) {
        *slot = px.cast_unsigned();
    }
    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.images.write().insert(
        handle,
        NsImageRecord {
            width: wu,
            height: hu,
            logical_width: f64::from(wu),
            logical_height: f64::from(hu),
            pixels,
        },
    );
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeCreateNSImageFromArrays([[I[I[I)J", Any)]
pub fn native_create_ns_image_from_arrays<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_arr = parameters.pop()?;
    let w_arr = parameters.pop()?;
    let buffers = parameters.pop()?;
    if buffers.is_null() || w_arr.is_null() || h_arr.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let ws = w_arr.as_int_vec_ref()?.to_vec();
    let hs = h_arr.as_int_vec_ref()?.to_vec();
    let (_cls, elements) = buffers.as_class_vec_ref()?;
    let n = elements.len().min(ws.len()).min(hs.len());
    if n == 0 {
        return Ok(Some(Value::Long(0)));
    }
    // Pick the first valid representation (or largest width).
    let mut best: Option<(usize, i32, i32)> = None;
    for (i, ((elem, &width), &height)) in elements
        .iter()
        .zip(ws.iter())
        .zip(hs.iter())
        .take(n)
        .enumerate()
    {
        let best_w = best.map_or(0, |(_, bw, _)| bw);
        if !elem.is_null() && width > best_w && height > 0 {
            best = Some((i, width, height));
        }
    }
    let Some((best_idx, best_w, best_h)) = best else {
        return Ok(Some(Value::Long(0)));
    };
    let Some(best_elem) = elements.get(best_idx) else {
        return Ok(Some(Value::Long(0)));
    };
    let wu = u32::try_from(best_w).unwrap_or(1);
    let hu = u32::try_from(best_h).unwrap_or(1);
    let src = best_elem.as_int_vec_ref()?;
    let count = (wu as usize).saturating_mul(hu as usize);
    let mut pixels = vec![0u32; count];
    for (slot, &px) in pixels.iter_mut().zip(src.iter()) {
        *slot = px.cast_unsigned();
    }

    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.images.write().insert(
        handle,
        NsImageRecord {
            width: wu,
            height: hu,
            logical_width: f64::from(wu),
            logical_height: f64::from(hu),
            pixels,
        },
    );
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeCreateNSImageFromBytes([B)J", Any)]
pub fn native_create_ns_image_from_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buffer = parameters.pop()?;
    if buffer.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    let handle = create_placeholder_icon(vm.as_ref(), 32, 32, 0xFF_C8_D8_E8)?;
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CImage.nativeCreateNSImageFromFileContents(Ljava/lang/String;)J",
    Any
)]
pub fn native_create_ns_image_from_file_contents<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    if file.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    let handle = create_placeholder_icon(vm.as_ref(), 32, 32, 0xFF_D8_E2_EC)?;
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeCreateNSImageFromIconSelector(I)J", Any)]
pub fn native_create_ns_image_from_icon_selector<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _selector = parameters.pop_int()?;
    let vm = thread.vm()?;
    let handle = create_placeholder_icon(vm.as_ref(), 32, 32, 0xFF_7A_B4_E8)?;
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CImage.nativeCreateNSImageFromImageName(Ljava/lang/String;)J",
    Any
)]
pub fn native_create_ns_image_from_image_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let name = parameters.pop()?;
    if name.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    let handle = create_placeholder_icon(vm.as_ref(), 32, 32, 0xFF_90_B8_E0)?;
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CImage.nativeCreateNSImageOfFileFromLaunchServices(Ljava/lang/String;)J",
    Any
)]
pub fn native_create_ns_image_of_file_from_launch_services<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let file = parameters.pop()?;
    if file.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let vm = thread.vm()?;
    let handle = create_placeholder_icon(vm.as_ref(), 32, 32, 0xFF_80_B4_E4)?;
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CImage.nativeGetNSImageRepresentationSizes(JDD)[Ljava/awt/geom/Dimension2D;",
    Any
)]
pub async fn native_get_ns_image_representation_sizes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let image = parameters.pop_long()?;
    let vm = thread.vm()?;
    let (iw, ih) = MacOsAwtState::try_for_vm(vm.as_ref())
        .and_then(|mac| {
            mac.images
                .read()
                .get(&image)
                .map(|r| (r.width.cast_signed(), r.height.cast_signed()))
        })
        .unwrap_or_else(|| {
            #[expect(clippy::cast_possible_truncation)]
            (w.round().max(1.0) as i32, h.round().max(1.0) as i32)
        });
    let dim = thread
        .object(
            "java/awt/Dimension",
            "II",
            &[Value::Int(iw), Value::Int(ih)],
        )
        .await?;
    let arr_class = vm.class("[Ljava/awt/geom/Dimension2D;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((arr_class, vec![dim]))?,
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CImage.nativeGetNSImageSize(J)Ljava/awt/geom/Dimension2D;",
    Any
)]
pub async fn native_get_ns_image_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let image = parameters.pop_long()?;
    let vm = thread.vm()?;
    let (w, h) = MacOsAwtState::try_for_vm(vm.as_ref())
        .and_then(|mac| {
            mac.images.read().get(&image).map(|r| {
                #[expect(clippy::cast_possible_truncation)]
                (
                    r.logical_width.round().max(1.0) as i32,
                    r.logical_height.round().max(1.0) as i32,
                )
            })
        })
        .unwrap_or((16, 16));
    let dim = thread
        .object("java/awt/Dimension", "II", &[Value::Int(w), Value::Int(h)])
        .await?;
    Ok(Some(dim))
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeGetPlatformImageBytes([III)[B", Any)]
pub fn native_get_platform_image_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let buffer = parameters.pop()?;
    if buffer.is_null() || w <= 0 || h <= 0 {
        return Ok(Some(Value::Object(None)));
    }
    let wu = u32::try_from(w).unwrap_or(1);
    let hu = u32::try_from(h).unwrap_or(1);
    let pixels: Vec<u32> = buffer
        .as_int_vec_ref()?
        .iter()
        .map(|&p| p.cast_unsigned())
        .collect();
    let png = encode_argb_as_png(&pixels, wu, hu);
    let signed: Vec<i8> = png.into_iter().map(u8::cast_signed).collect();
    let vm = thread.vm()?;
    Ok(Some(Value::new_object(
        vm.garbage_collector(),
        Reference::from(signed),
    )))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CImage.nativeResizeNSImageRepresentations(JDD)V",
    Any
)]
pub fn native_resize_ns_image_representations<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let image = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.images.write().get_mut(&image)
    {
        rec.logical_width = w.max(1.0);
        rec.logical_height = h.max(1.0);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CImage.nativeSetNSImageSize(JDD)V", Any)]
pub fn native_set_ns_image_size<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let image = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.images.write().get_mut(&image)
    {
        rec.logical_width = w.max(1.0);
        rec.logical_height = h.max(1.0);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_cimage_roundtrip() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let src = Value::new_object(
            vm.garbage_collector(),
            Reference::from(vec![0xFF_11_22_33u32.cast_signed(); 4]),
        );
        let Some(Value::Long(img)) = native_create_ns_image_from_array(
            thread.clone(),
            Parameters::new(vec![src.clone(), Value::Int(2), Value::Int(2)]),
        )?
        else {
            panic!("expected image ptr");
        };
        assert_ne!(img, 0);

        let dst = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 4]));
        native_copy_ns_image_into_array(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(img),
                dst.clone(),
                Value::Int(2),
                Value::Int(2),
                Value::Int(2),
                Value::Int(2),
            ]),
        )?;
        assert_eq!(
            dst.as_int_vec_ref()?.to_vec(),
            vec![0xFF_11_22_33u32.cast_signed(); 4]
        );

        let png = native_get_platform_image_bytes(
            thread.clone(),
            Parameters::new(vec![src, Value::Int(2), Value::Int(2)]),
        )?
        .expect("png bytes");
        assert!(png.as_byte_vec_ref()?.len() > 8);

        let sz = native_get_ns_image_size(thread.clone(), Parameters::new(vec![Value::Long(img)]))
            .await?
            .expect("dim");
        assert!(!sz.is_null());

        let reps = native_get_ns_image_representation_sizes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(img),
                Value::Double(2.0),
                Value::Double(2.0),
            ]),
        )
        .await?
        .expect("reps");
        assert!(!reps.is_null());

        assert_eq!(
            native_set_ns_image_size(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(img),
                    Value::Double(4.0),
                    Value::Double(4.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_resize_ns_image_representations(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(img),
                    Value::Double(4.0),
                    Value::Double(4.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_create_ns_image_from_arrays(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            Some(Value::Long(0))
        );
        assert_eq!(
            native_create_ns_image_from_bytes(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?,
            Some(Value::Long(0))
        );
        assert_eq!(
            native_create_ns_image_from_file_contents(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?,
            Some(Value::Long(0))
        );
        assert_eq!(
            native_create_ns_image_from_image_name(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?,
            Some(Value::Long(0))
        );
        assert_eq!(
            native_create_ns_image_of_file_from_launch_services(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?,
            Some(Value::Long(0))
        );
        let Some(Value::Long(icon)) = native_create_ns_image_from_icon_selector(
            thread,
            Parameters::new(vec![Value::Int(1)]),
        )?
        else {
            panic!("expected icon ptr");
        };
        assert_ne!(icon, 0);
        Ok(())
    }
}
