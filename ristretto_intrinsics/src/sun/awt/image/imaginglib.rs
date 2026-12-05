use crate::sun::java2d::software::rasterizer::{INTERP_BICUBIC, INTERP_BILINEAR};
use crate::sun::java2d::software::{
    SurfaceDesc, invert_affine, premultiply_argb, unpremultiply_argb,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

/// `java.awt.image.ConvolveOp.EDGE_NO_OP`.
const EDGE_NO_OP: i32 = 1;

struct RawRasterInfo {
    width: usize,
    height: usize,
    num_bands: usize,
    pixel_stride: usize,
    scanline_stride: usize,
    data_offsets: Vec<usize>,
    data: Value,
    kind: RasterDataKind,
}

#[derive(Clone, Copy)]
enum RasterDataKind {
    Byte,
    Short,
    Int,
}

fn inspect_raw_raster(raster: &Value) -> Result<Option<RawRasterInfo>> {
    if raster.is_null() {
        return Ok(None);
    }
    let obj = raster.as_object_ref()?;
    let width = usize::try_from(obj.value("width")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let height = usize::try_from(obj.value("height")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let num_bands =
        usize::try_from(obj.value("numBands")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let pixel_stride = usize::try_from(
        obj.value("pixelStride")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(1)
            .max(1),
    )
    .unwrap_or(1);
    let scanline_stride = usize::try_from(
        obj.value("scanlineStride")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0)
            .max(0),
    )
    .unwrap_or(0);
    let data = obj
        .value("data")
        .ok()
        .filter(|v| !v.is_null())
        .unwrap_or(Value::Object(None));
    let data_offsets: Vec<usize> = obj
        .value("dataOffsets")
        .ok()
        .filter(|v| !v.is_null())
        .and_then(|v| {
            v.as_int_vec_ref().ok().map(|s| {
                s.iter()
                    .map(|&x| usize::try_from(x.max(0)).unwrap_or(0))
                    .collect()
            })
        })
        .unwrap_or_default();

    if width == 0
        || height == 0
        || num_bands == 0
        || data.is_null()
        || data_offsets.len() < num_bands
    {
        return Ok(None);
    }
    let kind = if data.as_byte_vec_ref().is_ok() {
        RasterDataKind::Byte
    } else if data.as_short_vec_ref().is_ok() {
        RasterDataKind::Short
    } else if data.as_int_vec_ref().is_ok() {
        RasterDataKind::Int
    } else {
        return Ok(None);
    };
    Ok(Some(RawRasterInfo {
        width,
        height,
        num_bands,
        pixel_stride,
        scanline_stride,
        data_offsets,
        data,
        kind,
    }))
}

fn snapshot_raster_bands(info: &RawRasterInfo) -> Result<Vec<f64>> {
    let mut out = vec![0.0f64; info.width * info.height * info.num_bands];
    match info.kind {
        RasterDataKind::Byte => {
            let data = info.data.as_byte_vec_ref()?;
            for y in 0..info.height {
                for x in 0..info.width {
                    let base = y * info.scanline_stride + x * info.pixel_stride;
                    for b in 0..info.num_bands {
                        let off = info.data_offsets.get(b).copied().unwrap_or(0);
                        let v = data.get(base + off).copied().unwrap_or(0).cast_unsigned();
                        if let Some(slot) = out.get_mut((y * info.width + x) * info.num_bands + b) {
                            *slot = f64::from(v);
                        }
                    }
                }
            }
        }
        RasterDataKind::Short => {
            let data = info.data.as_short_vec_ref()?;
            for y in 0..info.height {
                for x in 0..info.width {
                    let base = y * info.scanline_stride + x * info.pixel_stride;
                    for b in 0..info.num_bands {
                        let off = info.data_offsets.get(b).copied().unwrap_or(0);
                        let v = data.get(base + off).copied().unwrap_or(0).cast_unsigned();
                        if let Some(slot) = out.get_mut((y * info.width + x) * info.num_bands + b) {
                            *slot = f64::from(v);
                        }
                    }
                }
            }
        }
        RasterDataKind::Int => {
            let data = info.data.as_int_vec_ref()?;
            for y in 0..info.height {
                for x in 0..info.width {
                    let base = y * info.scanline_stride + x * info.pixel_stride;
                    for b in 0..info.num_bands {
                        let off = info.data_offsets.get(b).copied().unwrap_or(0);
                        let v = data.get(base + off).copied().unwrap_or(0);
                        if let Some(slot) = out.get_mut((y * info.width + x) * info.num_bands + b) {
                            *slot = f64::from(v);
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

fn write_raster_bands(info: &RawRasterInfo, values: &[f64]) -> Result<()> {
    match info.kind {
        RasterDataKind::Byte => {
            let mut data = info.data.as_byte_vec_mut()?;
            for y in 0..info.height {
                for x in 0..info.width {
                    let base = y * info.scanline_stride + x * info.pixel_stride;
                    for b in 0..info.num_bands {
                        let off = info.data_offsets.get(b).copied().unwrap_or(0);
                        let v = values
                            .get((y * info.width + x) * info.num_bands + b)
                            .copied()
                            .unwrap_or(0.0);
                        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let clamped = (v + 0.5).clamp(0.0, 255.0) as u8;
                        if let Some(slot) = data.get_mut(base + off) {
                            *slot = clamped.cast_signed();
                        }
                    }
                }
            }
        }
        RasterDataKind::Short => {
            let mut data = info.data.as_short_vec_mut()?;
            for y in 0..info.height {
                for x in 0..info.width {
                    let base = y * info.scanline_stride + x * info.pixel_stride;
                    for b in 0..info.num_bands {
                        let off = info.data_offsets.get(b).copied().unwrap_or(0);
                        let v = values
                            .get((y * info.width + x) * info.num_bands + b)
                            .copied()
                            .unwrap_or(0.0);
                        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let clamped = (v + 0.5).clamp(0.0, 65535.0) as u16;
                        if let Some(slot) = data.get_mut(base + off) {
                            *slot = clamped.cast_signed();
                        }
                    }
                }
            }
        }
        RasterDataKind::Int => {
            let mut data = info.data.as_int_vec_mut()?;
            for y in 0..info.height {
                for x in 0..info.width {
                    let base = y * info.scanline_stride + x * info.pixel_stride;
                    for b in 0..info.num_bands {
                        let off = info.data_offsets.get(b).copied().unwrap_or(0);
                        let v = values
                            .get((y * info.width + x) * info.num_bands + b)
                            .copied()
                            .unwrap_or(0.0);
                        #[expect(clippy::cast_possible_truncation)]
                        let clamped =
                            v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
                        if let Some(slot) = data.get_mut(base + off) {
                            *slot = clamped;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

type KernelData = (usize, usize, usize, usize, Vec<f32>);

fn read_kernel(kernel_val: &Value) -> Result<Option<KernelData>> {
    if kernel_val.is_null() {
        return Ok(None);
    }
    let obj = kernel_val.as_object_ref()?;
    let kw = usize::try_from(obj.value("width")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let kh = usize::try_from(obj.value("height")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let x_orig = usize::try_from(obj.value("xOrigin")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let y_orig = usize::try_from(obj.value("yOrigin")?.as_i32().unwrap_or(0).max(0)).unwrap_or(0);
    let data_val = obj.value("data")?;
    if kw == 0 || kh == 0 || data_val.is_null() {
        return Ok(None);
    }
    let data = data_val.as_float_vec_ref()?.to_vec();
    if data.len() < kw * kh {
        return Ok(None);
    }
    Ok(Some((kw, kh, x_orig, y_orig, data)))
}

#[intrinsic_method(
    "sun/awt/image/ImagingLib.convolveBI(Ljava/awt/image/BufferedImage;Ljava/awt/image/BufferedImage;Ljava/awt/image/Kernel;I)I",
    Any
)]
pub fn convolve_bi<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let edge_hint = parameters.pop_int()?;
    let kernel_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;

    let Some((kw, kh, x_orig, y_orig, kdata)) = read_kernel(&kernel_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(src_desc) = SurfaceDesc::from_buffered_image(&src_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(dst_desc) = SurfaceDesc::from_buffered_image(&dst_val)? else {
        return Ok(Some(Value::Int(0)));
    };

    let src_snap = src_desc.snapshot_argb()?;
    let w = src_snap.width.min(dst_desc.width);
    let h = src_snap.height.min(dst_desc.height);
    let x_right = kw.saturating_sub(1).saturating_sub(x_orig);
    let y_bottom = kh.saturating_sub(1).saturating_sub(y_orig);

    // Convolve in premultiplied ARGB space (matching Java2D ConvolveOp spec).
    let src_pre: Vec<u32> = src_snap
        .pixels
        .iter()
        .map(|&px| premultiply_argb(px))
        .collect();

    dst_desc.with_writer(|writer| {
        for y in 0..h {
            let y_border = y < y_orig || y + y_bottom >= h;
            let yi = i32::try_from(y).unwrap_or(0);
            for x in 0..w {
                let xi = i32::try_from(x).unwrap_or(0);
                let x_border = x < x_orig || x + x_right >= w;
                if x_border || y_border {
                    let px = if edge_hint == EDGE_NO_OP {
                        src_snap.get(xi, yi)
                    } else {
                        0
                    };
                    writer.write_argb(xi, yi, px);
                    continue;
                }
                let mut sa = 0.0f64;
                let mut sr = 0.0f64;
                let mut sg = 0.0f64;
                let mut sb = 0.0f64;
                for ky in 0..kh {
                    let sy = y + ky - y_orig;
                    let row_off = sy * src_snap.width;
                    let k_row = ky * kw;
                    for kx in 0..kw {
                        let sx = x + kx - x_orig;
                        let weight = f64::from(kdata.get(k_row + kx).copied().unwrap_or(0.0));
                        let px = src_pre.get(row_off + sx).copied().unwrap_or(0);
                        sa = f64::mul_add(f64::from((px >> 24) & 0xFF), weight, sa);
                        sr = f64::mul_add(f64::from((px >> 16) & 0xFF), weight, sr);
                        sg = f64::mul_add(f64::from((px >> 8) & 0xFF), weight, sg);
                        sb = f64::mul_add(f64::from(px & 0xFF), weight, sb);
                    }
                }
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let ia = (sa + 0.5).clamp(0.0, 255.0) as u32;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let ir = (sr + 0.5).clamp(0.0, 255.0) as u32;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let ig = (sg + 0.5).clamp(0.0, 255.0) as u32;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let ib = (sb + 0.5).clamp(0.0, 255.0) as u32;
                let pre = (ia << 24) | (ir << 16) | (ig << 8) | ib;
                writer.write_argb(xi, yi, unpremultiply_argb(pre));
            }
        }
    })?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "sun/awt/image/ImagingLib.convolveRaster(Ljava/awt/image/Raster;Ljava/awt/image/Raster;Ljava/awt/image/Kernel;I)I",
    Any
)]
pub fn convolve_raster<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let edge_hint = parameters.pop_int()?;
    let kernel_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;

    let Some((kw, kh, x_orig, y_orig, kdata)) = read_kernel(&kernel_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(src_info) = inspect_raw_raster(&src_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(dst_info) = inspect_raw_raster(&dst_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    if src_info.num_bands != dst_info.num_bands {
        return Ok(Some(Value::Int(0)));
    }

    let src_vals = snapshot_raster_bands(&src_info)?;
    let w = src_info.width.min(dst_info.width);
    let h = src_info.height.min(dst_info.height);
    let nb = src_info.num_bands;
    let x_right = kw.saturating_sub(1).saturating_sub(x_orig);
    let y_bottom = kh.saturating_sub(1).saturating_sub(y_orig);

    let mut dst_vals = vec![0.0f64; dst_info.width * dst_info.height * nb];
    for y in 0..h {
        let y_border = y < y_orig || y + y_bottom >= h;
        for x in 0..w {
            let x_border = x < x_orig || x + x_right >= w;
            let dst_base = (y * dst_info.width + x) * nb;
            if x_border || y_border {
                if edge_hint == EDGE_NO_OP {
                    let src_base = (y * src_info.width + x) * nb;
                    for b in 0..nb {
                        if let Some(s) = dst_vals.get_mut(dst_base + b) {
                            *s = src_vals.get(src_base + b).copied().unwrap_or(0.0);
                        }
                    }
                }
                continue;
            }
            for b in 0..nb {
                let mut sum = 0.0f64;
                for ky in 0..kh {
                    let sy = y + ky - y_orig;
                    let k_row = ky * kw;
                    for kx in 0..kw {
                        let sx = x + kx - x_orig;
                        let w_k = f64::from(kdata.get(k_row + kx).copied().unwrap_or(0.0));
                        let sample = src_vals
                            .get((sy * src_info.width + sx) * nb + b)
                            .copied()
                            .unwrap_or(0.0);
                        sum = f64::mul_add(sample, w_k, sum);
                    }
                }
                if let Some(s) = dst_vals.get_mut(dst_base + b) {
                    *s = sum;
                }
            }
        }
    }

    write_raster_bands(&dst_info, &dst_vals)?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/image/ImagingLib.init()Z", Any)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}

fn extract_byte_luts(table_val: &Value) -> Result<Option<Vec<Vec<u8>>>> {
    if table_val.is_null() {
        return Ok(None);
    }
    let (_class, rows) = table_val.as_class_vec_ref()?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut luts = Vec::with_capacity(rows.len());
    for row in &rows {
        if row.is_null() {
            return Ok(None);
        }
        let bytes = row.as_byte_vec_ref()?;
        luts.push(bytes.iter().map(|&b| b.cast_unsigned()).collect());
    }
    Ok(Some(luts))
}

#[intrinsic_method(
    "sun/awt/image/ImagingLib.lookupByteBI(Ljava/awt/image/BufferedImage;Ljava/awt/image/BufferedImage;[[B)I",
    Any
)]
pub fn lookup_byte_bi<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let table_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;

    let Some(luts) = extract_byte_luts(&table_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(src_desc) = SurfaceDesc::from_buffered_image(&src_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(dst_desc) = SurfaceDesc::from_buffered_image(&dst_val)? else {
        return Ok(Some(Value::Int(0)));
    };

    let src_snap = src_desc.snapshot_argb()?;
    let width = src_snap.width.min(dst_desc.width);
    let height = src_snap.height.min(dst_desc.height);

    let map_ch = |band: usize, v: u32| -> u32 {
        let lut = luts
            .get(band)
            .or_else(|| luts.first())
            .map_or_default(Vec::as_slice);
        let idx = usize::try_from(v & 0xFF).unwrap_or(0);
        u32::from(
            lut.get(idx)
                .copied()
                .unwrap_or_else(|| u8::try_from(idx).unwrap_or(0)),
        )
    };

    let has_alpha_lut = luts.len() >= 4;
    dst_desc.with_writer(|writer| {
        for y in 0..height {
            let yi = i32::try_from(y).unwrap_or(0);
            for x in 0..width {
                let xi = i32::try_from(x).unwrap_or(0);
                let argb = src_snap.get(xi, yi);
                let alpha = (argb >> 24) & 0xFF;
                let red = (argb >> 16) & 0xFF;
                let green = (argb >> 8) & 0xFF;
                let blue = argb & 0xFF;

                let (nr, ng, nb, na) = if luts.len() == 1 {
                    (map_ch(0, red), map_ch(0, green), map_ch(0, blue), alpha)
                } else if has_alpha_lut {
                    (
                        map_ch(0, red),
                        map_ch(1, green),
                        map_ch(2, blue),
                        map_ch(3, alpha),
                    )
                } else {
                    (map_ch(0, red), map_ch(1, green), map_ch(2, blue), alpha)
                };
                writer.write_argb(xi, yi, (na << 24) | (nr << 16) | (ng << 8) | nb);
            }
        }
    })?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "sun/awt/image/ImagingLib.lookupByteRaster(Ljava/awt/image/Raster;Ljava/awt/image/Raster;[[B)I",
    Any
)]
pub fn lookup_byte_raster<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let table_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;

    let Some(luts) = extract_byte_luts(&table_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(src_info) = inspect_raw_raster(&src_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(dst_info) = inspect_raw_raster(&dst_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    if !matches!(src_info.kind, RasterDataKind::Byte)
        || !matches!(dst_info.kind, RasterDataKind::Byte)
        || src_info.num_bands != dst_info.num_bands
    {
        return Ok(Some(Value::Int(0)));
    }
    if luts.len() != 1 && luts.len() != src_info.num_bands {
        return Ok(Some(Value::Int(0)));
    }

    let src_vals = snapshot_raster_bands(&src_info)?;
    let w = src_info.width.min(dst_info.width);
    let h = src_info.height.min(dst_info.height);
    let nb = src_info.num_bands;
    let mut dst_vals = vec![0.0f64; dst_info.width * dst_info.height * nb];

    for y in 0..h {
        for x in 0..w {
            for b in 0..nb {
                let sample = src_vals
                    .get((y * src_info.width + x) * nb + b)
                    .copied()
                    .unwrap_or(0.0);
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let idx = usize::from((sample.clamp(0.0, 255.0)) as u8);
                let lut = luts
                    .get(b)
                    .or_else(|| luts.first())
                    .map_or_default(Vec::as_slice);
                let mapped = lut.get(idx).copied().unwrap_or(0);
                if let Some(s) = dst_vals.get_mut((y * dst_info.width + x) * nb + b) {
                    *s = f64::from(mapped);
                }
            }
        }
    }

    write_raster_bands(&dst_info, &dst_vals)?;
    Ok(Some(Value::Int(1)))
}

fn read_matrix_6(matrix_val: &Value) -> Result<Option<[f64; 6]>> {
    if matrix_val.is_null() {
        return Ok(None);
    }
    let vec = matrix_val.as_double_vec_ref()?;
    if vec.len() < 6 {
        return Ok(None);
    }
    Ok(Some([
        vec.first().copied().unwrap_or(1.0),
        vec.get(1).copied().unwrap_or(0.0),
        vec.get(2).copied().unwrap_or(0.0),
        vec.get(3).copied().unwrap_or(1.0),
        vec.get(4).copied().unwrap_or(0.0),
        vec.get(5).copied().unwrap_or(0.0),
    ]))
}

#[intrinsic_method(
    "sun/awt/image/ImagingLib.transformBI(Ljava/awt/image/BufferedImage;Ljava/awt/image/BufferedImage;[DI)I",
    Any
)]
pub fn transform_bi<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let interp_type = parameters.pop_int()?;
    let matrix_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;

    let Some(mat) = read_matrix_6(&matrix_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(inv) = invert_affine(mat) else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(src_desc) = SurfaceDesc::from_buffered_image(&src_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(dst_desc) = SurfaceDesc::from_buffered_image(&dst_val)? else {
        return Ok(Some(Value::Int(0)));
    };

    let src_snap = src_desc.snapshot_argb()?;
    #[expect(clippy::cast_precision_loss)]
    let src_width = src_snap.width as f64;
    #[expect(clippy::cast_precision_loss)]
    let src_height = src_snap.height as f64;
    let is_smooth = interp_type == INTERP_BILINEAR || interp_type == INTERP_BICUBIC;

    dst_desc.with_writer(|writer| {
        for y in 0..writer.height() {
            let dy = f64::from(y);
            for x in 0..writer.width() {
                let dx = f64::from(x);
                let sx = f64::mul_add(inv[2], dy, inv[0] * dx) + inv[4];
                let sy = f64::mul_add(inv[3], dy, inv[1] * dx) + inv[5];
                if sx >= 0.0 && sx < src_width && sy >= 0.0 && sy < src_height {
                    let sample_x = if is_smooth { sx + 0.5 } else { sx };
                    let sample_y = if is_smooth { sy + 0.5 } else { sy };
                    let px = src_snap.sample(sample_x, sample_y, interp_type);
                    writer.write_argb(x, y, px);
                } else {
                    writer.write_argb(x, y, 0);
                }
            }
        }
    })?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method(
    "sun/awt/image/ImagingLib.transformRaster(Ljava/awt/image/Raster;Ljava/awt/image/Raster;[DI)I",
    Any
)]
pub fn transform_raster<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let interp_type = parameters.pop_int()?;
    let matrix_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;

    let Some(mat) = read_matrix_6(&matrix_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(inv) = invert_affine(mat) else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(src_info) = inspect_raw_raster(&src_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    let Some(dst_info) = inspect_raw_raster(&dst_val)? else {
        return Ok(Some(Value::Int(0)));
    };
    if src_info.num_bands != dst_info.num_bands {
        return Ok(Some(Value::Int(0)));
    }

    let src_vals = snapshot_raster_bands(&src_info)?;
    let nb = src_info.num_bands;
    #[expect(clippy::cast_precision_loss)]
    let src_width = src_info.width as f64;
    #[expect(clippy::cast_precision_loss)]
    let src_height = src_info.height as f64;
    let max_x = src_info.width.saturating_sub(1);
    let max_y = src_info.height.saturating_sub(1);
    let mut dst_vals = vec![0.0f64; dst_info.width * dst_info.height * nb];

    let get_band = |x: usize, y: usize, b: usize| -> f64 {
        src_vals
            .get((y.min(max_y) * src_info.width + x.min(max_x)) * nb + b)
            .copied()
            .unwrap_or(0.0)
    };

    for y in 0..dst_info.height {
        #[expect(clippy::cast_precision_loss)]
        let dy = y as f64;
        for x in 0..dst_info.width {
            #[expect(clippy::cast_precision_loss)]
            let dx = x as f64;
            let sx = f64::mul_add(inv[2], dy, inv[0] * dx) + inv[4];
            let sy = f64::mul_add(inv[3], dy, inv[1] * dx) + inv[5];
            if sx < 0.0 || sx >= src_width || sy < 0.0 || sy >= src_height {
                continue;
            }
            let dst_base = (y * dst_info.width + x) * nb;
            if interp_type == INTERP_BILINEAR || interp_type == INTERP_BICUBIC {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let x0 = sx.floor() as usize;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let y0 = sy.floor() as usize;
                #[expect(clippy::cast_precision_loss)]
                let wx = sx - x0 as f64;
                #[expect(clippy::cast_precision_loss)]
                let wy = sy - y0 as f64;
                for b in 0..nb {
                    let v00 = get_band(x0, y0, b);
                    let v10 = get_band(x0 + 1, y0, b);
                    let v01 = get_band(x0, y0 + 1, b);
                    let v11 = get_band(x0 + 1, y0 + 1, b);
                    let top = f64::mul_add(v10 - v00, wx, v00);
                    let bot = f64::mul_add(v11 - v01, wx, v01);
                    if let Some(s) = dst_vals.get_mut(dst_base + b) {
                        *s = (bot - top).mul_add(wy, top);
                    }
                }
            } else {
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let ix = sx.floor() as usize;
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let iy = sy.floor() as usize;
                for b in 0..nb {
                    if let Some(s) = dst_vals.get_mut(dst_base + b) {
                        *s = get_band(ix, iy, b);
                    }
                }
            }
        }
    }

    write_raster_bands(&dst_info, &dst_vals)?;
    Ok(Some(Value::Int(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_init() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = init(thread, Parameters::default())?;
        assert_eq!(result, Some(Value::from(true)));
        Ok(())
    }

    #[tokio::test]
    async fn test_imaging_lib_null_inputs() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            convolve_bi(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            convolve_raster(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            lookup_byte_bi(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            lookup_byte_raster(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            transform_bi(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(1),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            transform_raster(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(1),
                ]),
            )?,
            Some(Value::Int(0))
        );
        Ok(())
    }
}
