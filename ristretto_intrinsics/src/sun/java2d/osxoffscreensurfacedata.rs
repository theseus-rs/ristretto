use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::java2d::software::{Java2DState, SurfaceDesc};
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, OsxSurfaceBuffers};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

fn buffer_address(buf: &Value) -> Option<i64> {
    if buf.is_null() {
        return None;
    }
    let addr = buf
        .as_object_ref()
        .ok()?
        .value("address")
        .ok()?
        .as_i64()
        .ok()?;
    (addr != 0).then_some(addr)
}

#[intrinsic_method("sun/java2d/OSXOffScreenSurfaceData.clearSurfacePixels(II)Z", Any)]
pub fn clear_surface_pixels<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or(Value::Object(None));
    if this.is_null() || w <= 0 || h <= 0 {
        return Ok(Some(Value::from(true)));
    }
    let vm = thread.vm()?;
    if let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &this)? {
        desc.with_writer(|writer| {
            let max_x = w.min(writer.width());
            let max_y = h.min(writer.height());
            for py in 0..max_y {
                for px in 0..max_x {
                    writer.write_argb(px, py, 0);
                }
            }
        })?;
    }
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/java2d/OSXOffScreenSurfaceData.getSurfaceData(Ljava/awt/image/BufferedImage;)Lsun/java2d/SurfaceData;",
    Any
)]
pub fn get_surface_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buf_img = parameters.pop()?;
    let Value::Object(Some(target_gc)) = &buf_img else {
        return Ok(Some(Value::Object(None)));
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let cache = mac.buffered_image_surfaces.read();
        for (k, v) in cache.iter() {
            if k.ptr_eq(target_gc) {
                return Ok(Some(v.clone()));
            }
        }
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/java2d/OSXOffScreenSurfaceData.initCustomRaster(Ljava/nio/IntBuffer;IILjava/nio/ByteBuffer;Ljava/lang/Object;Ljava/nio/ByteBuffer;)V",
    Any
)]
pub fn init_custom_raster<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_image_info = parameters.pop()?;
    let j_graphics_state_object = parameters.pop()?;
    let j_graphics_state = parameters.pop()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let _array = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or(Value::Object(None));

    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let w = u32::try_from(width.max(1)).unwrap_or(1);
    let h = u32::try_from(height.max(1)).unwrap_or(1);
    let pix = awt.create_pixmap(w, h, 32);
    let p_data = awt.register_surface_for_drawable(pix);

    mac.osx_surfaces.write().insert(
        p_data,
        OsxSurfaceBuffers {
            graphics_states: j_graphics_state,
            graphics_states_object: j_graphics_state_object,
            image_info: j_image_info,
        },
    );
    if !this.is_null() {
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/OSXOffScreenSurfaceData.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/OSXOffScreenSurfaceData.initRaster(Ljava/lang/Object;IIIIILjava/awt/image/IndexColorModel;ILjava/nio/ByteBuffer;Ljava/lang/Object;Ljava/nio/ByteBuffer;)V",
    Any
)]
pub fn init_raster<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let j_image_info = parameters.pop()?;
    let j_graphics_state_object = parameters.pop()?;
    let j_graphics_state = parameters.pop()?;
    let _type = parameters.pop_int()?;
    let _icm = parameters.pop()?;
    let scan_stride = parameters.pop_int()?;
    let pixel_stride = parameters.pop_int()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let offset = parameters.pop_int()?;
    let _array = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or(Value::Object(None));

    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let j2d = Java2DState::for_vm(vm.as_ref())?;

    let w = u32::try_from(width.max(1)).unwrap_or(1);
    let h = u32::try_from(height.max(1)).unwrap_or(1);
    let pix = awt.create_pixmap(w, h, 32);
    let p_data = awt.register_surface_for_drawable(pix);

    j2d.surfaces.write().insert(
        p_data,
        crate::sun::java2d::software::BufImgRasterMeta {
            offset,
            bit_offset: 0,
            width,
            height,
            pix_stride: pixel_stride,
            scan_stride,
        },
    );
    mac.osx_surfaces.write().insert(
        p_data,
        OsxSurfaceBuffers {
            graphics_states: j_graphics_state,
            graphics_states_object: j_graphics_state_object,
            image_info: j_image_info,
        },
    );
    if !this.is_null() {
        let mut obj = this.as_object_mut()?;
        let _ = obj.set_value("pData", Value::Long(p_data));
        let _ = obj.set_value("valid", Value::from(true));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/OSXOffScreenSurfaceData.setSurfaceData(Ljava/awt/image/BufferedImage;Lsun/java2d/SurfaceData;)V",
    Any
)]
pub fn set_surface_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let s_data = parameters.pop()?;
    let buf_img = parameters.pop()?;
    let Value::Object(Some(target_gc)) = buf_img else {
        return Ok(None);
    };
    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let mut cache = mac.buffered_image_surfaces.write();
    if let Some(pos) = cache.iter().position(|(k, _)| k.ptr_eq(&target_gc)) {
        if s_data.is_null() {
            cache.remove(pos);
        } else if let Some(entry) = cache.get_mut(pos) {
            entry.1 = s_data;
        }
    } else if !s_data.is_null() {
        if cache.len() >= 256 {
            cache.remove(0);
        }
        cache.push((target_gc, s_data));
    }
    Ok(None)
}

#[intrinsic_method("sun/java2d/OSXOffScreenSurfaceData.syncToJavaPixels()V", Any)]
pub fn sync_to_java_pixels<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or(Value::Object(None));
    if this.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let image_info = this
        .as_object_ref()
        .ok()
        .and_then(|o| o.value("fImageInfo").ok())
        .unwrap_or(Value::Object(None));
    if let Some(addr) = buffer_address(&image_info) {
        // Clear kNativePixelsChangedIndex (slot 1 = byte offset 4).
        let zero = 0i32.to_ne_bytes();
        vm.native_memory().write_bytes(addr + 4, &zero);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/OSXOffScreenSurfaceData.xorSurfacePixels(Lsun/java2d/SurfaceData;IIIII)Z",
    Any
)]
pub fn xor_surface_pixels<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color_xor = parameters.pop_int()?;
    let src = parameters.pop()?;
    let this = parameters.pop().ok().unwrap_or(Value::Object(None));

    if this.is_null() || src.is_null() || w <= 0 || h <= 0 {
        return Ok(Some(Value::from(true)));
    }
    let vm = thread.vm()?;
    let Some(src_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &src)? else {
        return Ok(Some(Value::from(false)));
    };
    let snap = src_desc.snapshot_argb()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &this)? else {
        return Ok(Some(Value::from(false)));
    };
    let xor_mask = color_xor.cast_unsigned() & 0x00FF_FFFF;
    dst_desc.with_writer(|writer| {
        for row in 0..h {
            let dy = y.saturating_add(row);
            let Ok(sy) = usize::try_from(row) else {
                continue;
            };
            if sy >= snap.height {
                break;
            }
            for col in 0..w {
                let dx = x.saturating_add(col);
                let Ok(sx) = usize::try_from(col) else {
                    continue;
                };
                if sx >= snap.width {
                    break;
                }
                let Some(&src_px) = snap.pixels.get(sy * snap.width + sx) else {
                    continue;
                };
                if (src_px >> 24) == 0 {
                    continue;
                }
                let dst_px = writer.read_argb(dx, dy);
                let out = ((dst_px ^ src_px ^ xor_mask) & 0x00FF_FFFF) | (dst_px & 0xFF00_0000);
                writer.write_argb(dx, dy, out);
            }
        }
    })?;
    Ok(Some(Value::from(true)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_clear_surface_pixels() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = clear_surface_pixels(
            thread,
            Parameters::new(vec![Value::Int(10), Value::Int(10)]),
        )?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_get_and_set_surface_data() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            get_surface_data(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Object(None))
        );
        assert_eq!(
            set_surface_data(
                thread,
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            None
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_init_rasters_and_sync() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            init_custom_raster(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(16),
                    Value::Int(16),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        assert_eq!(
            init_raster(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(16),
                    Value::Int(16),
                    Value::Int(1),
                    Value::Int(16),
                    Value::Object(None),
                    Value::Int(2),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            None
        );
        assert_eq!(
            sync_to_java_pixels(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            xor_surface_pixels(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::from(true))
        );
        Ok(())
    }
}
