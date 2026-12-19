use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
use crate::sun::java2d::software::{ClipRegion, CompositeOp};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

fn surface_pdata(surface_data: &Value) -> i64 {
    if surface_data.is_null() {
        return 0;
    }
    surface_data
        .as_object_ref()
        .ok()
        .and_then(|o| o.value("pData").ok())
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

#[expect(clippy::too_many_arguments)]
fn put_pixel(
    pixels: &mut [u32],
    stride: u32,
    height: u32,
    ox: i32,
    oy: i32,
    x: i32,
    y: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if !clip.contains(x, y) {
        return;
    }
    let px = x + ox;
    let py = y + oy;
    if px < 0 || py < 0 {
        return;
    }
    let ux = usize::try_from(px).unwrap_or(usize::MAX);
    let uy = usize::try_from(py).unwrap_or(usize::MAX);
    let w = stride as usize;
    let h = height as usize;
    if ux >= w || uy >= h {
        return;
    }
    if let Some(slot) = pixels.get_mut(uy * w + ux) {
        *slot = comp.blend_argb(color, *slot, 255);
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_line_buf(
    pixels: &mut [u32],
    w: u32,
    h: u32,
    ox: i32,
    oy: i32,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    let mut cx = x1;
    let mut cy = y1;
    let dx = (x2 - cx).abs();
    let dy = -(y2 - cy).abs();
    let sx = if cx < x2 { 1 } else { -1 };
    let sy = if cy < y2 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        put_pixel(pixels, w, h, ox, oy, cx, cy, clip, comp, color);
        if cx == x2 && cy == y2 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            cx += sx;
        }
        if e2 <= dx {
            err += dx;
            cy += sy;
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn fill_rect_buf(
    pixels: &mut [u32],
    w: u32,
    h: u32,
    ox: i32,
    oy: i32,
    x: i32,
    y: i32,
    rw: i32,
    rh: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if rw <= 0 || rh <= 0 || clip.is_empty() {
        return;
    }
    clip.for_each_clipped_rect(
        x,
        y,
        x.saturating_add(rw),
        y.saturating_add(rh),
        |rx0, ry0, rx1, ry1| {
            let fx0 = (rx0 + ox).max(0);
            let fy0 = (ry0 + oy).max(0);
            let fx1 = (rx1 + ox).min(w.cast_signed());
            let fy1 = (ry1 + oy).min(h.cast_signed());
            if fx1 <= fx0 || fy1 <= fy0 {
                return;
            }
            let stride = w as usize;
            for py in fy0..fy1 {
                let row = usize::try_from(py).unwrap_or(0) * stride;
                for px in fx0..fx1 {
                    let idx = row + usize::try_from(px).unwrap_or(0);
                    if let Some(slot) = pixels.get_mut(idx) {
                        *slot = comp.blend_argb(color, *slot, 255);
                    }
                }
            }
        },
    );
}

#[expect(clippy::too_many_arguments)]
fn draw_round_rect_buf(
    pixels: &mut [u32],
    buf_w: u32,
    buf_h: u32,
    ox: i32,
    oy: i32,
    x: i32,
    y: i32,
    rw: i32,
    rh: i32,
    arc_w: i32,
    arc_h: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if rw < 0 || rh < 0 {
        return;
    }
    let rx = (arc_w.max(0) / 2).min(rw / 2);
    let ry = (arc_h.max(0) / 2).min(rh / 2);
    let mut line = |x1, y1, x2, y2| {
        draw_line_buf(
            pixels, buf_w, buf_h, ox, oy, x1, y1, x2, y2, clip, comp, color,
        );
    };
    if rx <= 1 || ry <= 1 {
        line(x, y, x + rw, y);
        line(x, y + rh, x + rw, y + rh);
        line(x, y, x, y + rh);
        line(x + rw, y, x + rw, y + rh);
        return;
    }
    line(x + rx, y, x + rw - rx, y);
    line(x + rx, y + rh, x + rw - rx, y + rh);
    line(x, y + ry, x, y + rh - ry);
    line(x + rw, y + ry, x + rw, y + rh - ry);

    let steps = (rx + ry).max(8) * 2;
    let frx = f64::from(rx);
    let fry = f64::from(ry);
    for step in 0..=steps {
        let angle = std::f64::consts::FRAC_PI_2 * f64::from(step) / f64::from(steps);
        #[expect(clippy::cast_possible_truncation)]
        let dx = (frx * angle.cos()).round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let dy = (fry * angle.sin()).round() as i32;
        for (px, py) in [
            (x + rx - dx, y + ry - dy),
            (x + rw - rx + dx, y + ry - dy),
            (x + rx - dx, y + rh - ry + dy),
            (x + rw - rx + dx, y + rh - ry + dy),
        ] {
            put_pixel(pixels, buf_w, buf_h, ox, oy, px, py, clip, comp, color);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn fill_round_rect_buf(
    pixels: &mut [u32],
    buf_w: u32,
    buf_h: u32,
    ox: i32,
    oy: i32,
    x: i32,
    y: i32,
    rw: i32,
    rh: i32,
    arc_w: i32,
    arc_h: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if rw <= 0 || rh <= 0 {
        return;
    }
    let rx = (arc_w.max(0) / 2).min(rw / 2);
    let ry = (arc_h.max(0) / 2).min(rh / 2);
    if rx <= 1 || ry <= 1 {
        fill_rect_buf(
            pixels, buf_w, buf_h, ox, oy, x, y, rw, rh, clip, comp, color,
        );
        return;
    }
    let frx = f64::from(rx);
    let fry = f64::from(ry);
    for py in y..(y + rh) {
        let inset = if py < y + ry {
            let dy = f64::from(y + ry - py) - 0.5;
            let norm = dy / fry;
            let frac = norm.mul_add(-norm, 1.0).max(0.0).sqrt();
            #[expect(clippy::cast_possible_truncation)]
            let dx = (frx * (1.0 - frac)).round() as i32;
            dx
        } else if py >= y + rh - ry {
            let dy = f64::from(py - (y + rh - ry)) + 0.5;
            let norm = dy / fry;
            let frac = norm.mul_add(-norm, 1.0).max(0.0).sqrt();
            #[expect(clippy::cast_possible_truncation)]
            let dx = (frx * (1.0 - frac)).round() as i32;
            dx
        } else {
            0
        };
        for px in (x + inset)..(x + rw - inset) {
            put_pixel(pixels, buf_w, buf_h, ox, oy, px, py, clip, comp, color);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn draw_arc_buf(
    pixels: &mut [u32],
    w: u32,
    h: u32,
    ox: i32,
    oy: i32,
    x: i32,
    y: i32,
    ew: i32,
    eh: i32,
    start_deg: i32,
    extent_deg: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if ew <= 0 || eh <= 0 || extent_deg == 0 {
        return;
    }
    let rx = f64::from(ew) * 0.5;
    let ry = f64::from(eh) * 0.5;
    let cx = f64::from(x) + rx;
    let cy = f64::from(y) + ry;
    let clamped_extent = extent_deg.clamp(-360, 360);
    let steps = ((ew + eh) * 2).max(24);
    for i in 0..=steps {
        let deg =
            f64::from(start_deg) + f64::from(clamped_extent) * f64::from(i) / f64::from(steps);
        let rad = deg.to_radians();
        #[expect(clippy::cast_possible_truncation)]
        let px = rx.mul_add(rad.cos(), cx).round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let py = ry.mul_add(-rad.sin(), cy).round() as i32;
        put_pixel(pixels, w, h, ox, oy, px, py, clip, comp, color);
    }
}

#[expect(clippy::too_many_arguments)]
fn fill_arc_buf(
    pixels: &mut [u32],
    w: u32,
    h: u32,
    ox: i32,
    oy: i32,
    x: i32,
    y: i32,
    ew: i32,
    eh: i32,
    start_deg: i32,
    extent_deg: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if ew <= 0 || eh <= 0 || extent_deg == 0 {
        return;
    }
    let rx = f64::from(ew) * 0.5;
    let ry = f64::from(eh) * 0.5;
    let cx = f64::from(x) + rx;
    let cy = f64::from(y) + ry;
    let full = extent_deg.abs() >= 360;
    let norm_start = f64::from(start_deg).rem_euclid(360.0);
    let ext = f64::from(extent_deg);
    for py in y..(y + eh) {
        let dy = (f64::from(py) + 0.5 - cy) / ry;
        let dy2 = dy * dy;
        if dy2 > 1.0 {
            continue;
        }
        let span = (1.0 - dy2).sqrt() * rx;
        #[expect(clippy::cast_possible_truncation)]
        let x0 = (cx - span).ceil() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let x1 = (cx + span).floor() as i32;
        for px in x0..=x1 {
            if !full {
                let dx = (f64::from(px) + 0.5 - cx) / rx;
                let angle = (-dy).atan2(dx).to_degrees().rem_euclid(360.0);
                let in_arc = if ext > 0.0 {
                    (angle - norm_start).rem_euclid(360.0) <= ext
                } else {
                    (norm_start - angle).rem_euclid(360.0) <= -ext
                };
                if !in_arc {
                    continue;
                }
            }
            put_pixel(pixels, w, h, ox, oy, px, py, clip, comp, color);
        }
    }
}

#[expect(clippy::too_many_arguments)]
fn fill_polygon_buf(
    pixels: &mut [u32],
    buf_w: u32,
    buf_h: u32,
    ox: i32,
    oy: i32,
    xs: &[i32],
    ys: &[i32],
    count: usize,
    trans_x: i32,
    trans_y: i32,
    clip: &ClipRegion,
    comp: CompositeOp,
    color: u32,
) {
    if count < 3 {
        return;
    }
    let (Some(slice_x), Some(slice_y)) = (xs.get(..count), ys.get(..count)) else {
        return;
    };
    let min_y = slice_y.iter().copied().min().unwrap_or(0);
    let max_y = slice_y.iter().copied().max().unwrap_or(0);
    let mut nodes = Vec::with_capacity(count);
    for py in min_y..=max_y {
        nodes.clear();
        let mut prev = count - 1;
        for idx in 0..count {
            let yi = slice_y.get(idx).copied().unwrap_or(0);
            let yj = slice_y.get(prev).copied().unwrap_or(0);
            if (yi < py && yj >= py) || (yj < py && yi >= py) {
                let xi = f64::from(slice_x.get(idx).copied().unwrap_or(0));
                let xj = f64::from(slice_x.get(prev).copied().unwrap_or(0));
                let ratio = f64::from(py - yi) / f64::from(yj - yi);
                let x_hit = ratio.mul_add(xj - xi, xi);
                #[expect(clippy::cast_possible_truncation)]
                nodes.push(x_hit.round() as i32);
            }
            prev = idx;
        }
        nodes.sort_unstable();
        for &[p0, p1] in nodes.as_chunks::<2>().0 {
            for px in p0..=p1 {
                put_pixel(
                    pixels,
                    buf_w,
                    buf_h,
                    ox,
                    oy,
                    px + trans_x,
                    py + trans_y,
                    clip,
                    comp,
                    color,
                );
            }
        }
    }
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.devCopyArea(Lsun/java2d/windows/GDIWindowSurfaceData;IIIIII)V",
    Any
)]
pub fn dev_copy_area<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dy = parameters.pop_int()?;
    let dx = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let wsd = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&wsd);
    if p_data == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let target = state.surfaces.read().get(&p_data).copied();
    if let Some(target) = target {
        let drawable = match target {
            SurfaceTarget::Window { handle } => handle,
            SurfaceTarget::Pixmap { id } => id,
        };
        state.copy_drawable_area(
            vm.as_ref(),
            drawable,
            drawable,
            src_x,
            src_y,
            src_x + dx,
            src_y + dy,
            width,
            height,
        );
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doDrawArc(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIIIII)V",
    Any
)]
pub fn do_draw_arc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let angle_extent = parameters.pop_int()?;
    let angle_start = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        draw_arc_buf(
            px,
            sw,
            sh,
            ox,
            oy,
            x,
            y,
            w,
            h,
            angle_start,
            angle_extent,
            &clip,
            comp,
            color,
        );
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doDrawLine(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIII)V",
    Any
)]
pub fn do_draw_line<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y2 = parameters.pop_int()?;
    let x2 = parameters.pop_int()?;
    let y1 = parameters.pop_int()?;
    let x1 = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        draw_line_buf(px, sw, sh, ox, oy, x1, y1, x2, y2, &clip, comp, color);
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doDrawOval(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIII)V",
    Any
)]
pub fn do_draw_oval<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        draw_arc_buf(px, sw, sh, ox, oy, x, y, w, h, 0, 360, &clip, comp, color);
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doDrawPoly(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;III[I[IIZ)V",
    Any
)]
pub fn do_draw_poly<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isclosed = parameters.pop_bool()?;
    let npoints = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let ypointsarray = parameters.pop()?;
    let xpointsarray = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 || xpointsarray.is_null() || ypointsarray.is_null() || npoints < 2 {
        return Ok(None);
    }
    let xs = xpointsarray.as_int_vec_ref()?.to_vec();
    let ys = ypointsarray.as_int_vec_ref()?.to_vec();
    let n = npoints.min(xs.len()).min(ys.len());
    if n < 2 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        for i in 0..(n - 1) {
            let x1 = xs.get(i).copied().unwrap_or(0) + trans_x;
            let y1 = ys.get(i).copied().unwrap_or(0) + trans_y;
            let x2 = xs.get(i + 1).copied().unwrap_or(0) + trans_x;
            let y2 = ys.get(i + 1).copied().unwrap_or(0) + trans_y;
            draw_line_buf(px, sw, sh, ox, oy, x1, y1, x2, y2, &clip, comp, color);
        }
        if isclosed {
            let x1 = xs.get(n - 1).copied().unwrap_or(0) + trans_x;
            let y1 = ys.get(n - 1).copied().unwrap_or(0) + trans_y;
            let x2 = xs.first().copied().unwrap_or(0) + trans_x;
            let y2 = ys.first().copied().unwrap_or(0) + trans_y;
            draw_line_buf(px, sw, sh, ox, oy, x1, y1, x2, y2, &clip, comp, color);
        }
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doDrawRect(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIII)V",
    Any
)]
pub fn do_draw_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 || w < 0 || h < 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        draw_line_buf(px, sw, sh, ox, oy, x, y, x + w, y, &clip, comp, color);
        draw_line_buf(
            px,
            sw,
            sh,
            ox,
            oy,
            x,
            y + h,
            x + w,
            y + h,
            &clip,
            comp,
            color,
        );
        draw_line_buf(px, sw, sh, ox, oy, x, y, x, y + h, &clip, comp, color);
        draw_line_buf(
            px,
            sw,
            sh,
            ox,
            oy,
            x + w,
            y,
            x + w,
            y + h,
            &clip,
            comp,
            color,
        );
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doDrawRoundRect(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIIIII)V",
    Any
)]
pub fn do_draw_round_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arc_h = parameters.pop_int()?;
    let arc_w = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        draw_round_rect_buf(
            px, sw, sh, ox, oy, x, y, w, h, arc_w, arc_h, &clip, comp, color,
        );
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doFillArc(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIIIII)V",
    Any
)]
pub fn do_fill_arc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let angle_extent = parameters.pop_int()?;
    let angle_start = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        fill_arc_buf(
            px,
            sw,
            sh,
            ox,
            oy,
            x,
            y,
            w,
            h,
            angle_start,
            angle_extent,
            &clip,
            comp,
            color,
        );
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doFillOval(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIII)V",
    Any
)]
pub fn do_fill_oval<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        fill_arc_buf(px, sw, sh, ox, oy, x, y, w, h, 0, 360, &clip, comp, color);
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doFillPoly(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;III[I[II)V",
    Any
)]
pub fn do_fill_poly<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let npoints = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let ypointsarray = parameters.pop()?;
    let xpointsarray = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 || xpointsarray.is_null() || ypointsarray.is_null() || npoints < 3 {
        return Ok(None);
    }
    let xs = xpointsarray.as_int_vec_ref()?.to_vec();
    let ys = ypointsarray.as_int_vec_ref()?.to_vec();
    let n = npoints.min(xs.len()).min(ys.len());
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        fill_polygon_buf(
            px, sw, sh, ox, oy, &xs, &ys, n, trans_x, trans_y, &clip, comp, color,
        );
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doFillRect(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIII)V",
    Any
)]
pub fn do_fill_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        fill_rect_buf(px, sw, sh, ox, oy, x, y, w, h, &clip, comp, color);
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doFillRoundRect(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIIIIII)V",
    Any
)]
pub fn do_fill_round_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arc_h = parameters.pop_int()?;
    let arc_w = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 {
        return Ok(None);
    }
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        fill_round_rect_buf(
            px, sw, sh, ox, oy, x, y, w, h, arc_w, arc_h, &clip, comp, color,
        );
    });
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/windows/GDIRenderer.doShape(Lsun/java2d/windows/GDIWindowSurfaceData;Lsun/java2d/pipe/Region;Ljava/awt/Composite;IIILjava/awt/geom/Path2D$Float;Z)V",
    Any
)]
#[expect(clippy::too_many_lines)]
pub fn do_shape<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isfill = parameters.pop_bool()?;
    let p2df = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let color = parameters.pop_int()?.cast_unsigned();
    let comp_val = parameters.pop()?;
    let clip_val = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    let p_data = surface_pdata(&s_data);
    if p_data == 0 || p2df.is_null() {
        return Ok(None);
    }
    let (types, coords, num_types) = {
        let obj = p2df.as_object_ref()?;
        let num_types = usize::try_from(
            obj.value("numTypes")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0);
        let types = obj
            .value("pointTypes")
            .ok()
            .and_then(|v| v.as_byte_vec_ref().ok().map(|b| b.to_vec()))
            .unwrap_or_default();
        let coords = obj
            .value("floatCoords")
            .ok()
            .and_then(|v| v.as_float_vec_ref().ok().map(|c| c.to_vec()))
            .unwrap_or_default();
        (types, coords, num_types)
    };
    let clip = ClipRegion::from_region_value(&clip_val)?;
    let comp = CompositeOp::from_composite_value(&comp_val);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let _ = state.with_surface_pixels_mut(vm.as_ref(), p_data, |px, sw, sh, ox, oy| {
        let mut ci = 0usize;
        let mut cur_x = 0i32;
        let mut cur_y = 0i32;
        let mut start_x = 0i32;
        let mut start_y = 0i32;
        let mut poly_x = Vec::new();
        let mut poly_y = Vec::new();
        for &t in types.iter().take(num_types) {
            match t {
                0 => {
                    if let (Some(&fx), Some(&fy)) = (coords.get(ci), coords.get(ci + 1)) {
                        #[expect(clippy::cast_possible_truncation)]
                        let x = fx.round() as i32;
                        #[expect(clippy::cast_possible_truncation)]
                        let y = fy.round() as i32;
                        cur_x = x;
                        cur_y = y;
                        start_x = x;
                        start_y = y;
                        if isfill {
                            if poly_x.len() >= 3 {
                                fill_polygon_buf(
                                    px,
                                    sw,
                                    sh,
                                    ox,
                                    oy,
                                    &poly_x,
                                    &poly_y,
                                    poly_x.len(),
                                    trans_x,
                                    trans_y,
                                    &clip,
                                    comp,
                                    color,
                                );
                            }
                            poly_x.clear();
                            poly_y.clear();
                            poly_x.push(x);
                            poly_y.push(y);
                        }
                        ci += 2;
                    }
                }
                1 => {
                    if let (Some(&fx), Some(&fy)) = (coords.get(ci), coords.get(ci + 1)) {
                        #[expect(clippy::cast_possible_truncation)]
                        let nx = fx.round() as i32;
                        #[expect(clippy::cast_possible_truncation)]
                        let ny = fy.round() as i32;
                        if isfill {
                            poly_x.push(nx);
                            poly_y.push(ny);
                        } else {
                            draw_line_buf(
                                px,
                                sw,
                                sh,
                                ox,
                                oy,
                                cur_x + trans_x,
                                cur_y + trans_y,
                                nx + trans_x,
                                ny + trans_y,
                                &clip,
                                comp,
                                color,
                            );
                        }
                        cur_x = nx;
                        cur_y = ny;
                        ci += 2;
                    }
                }
                2 => {
                    if let (Some(&fx), Some(&fy)) = (coords.get(ci + 2), coords.get(ci + 3)) {
                        #[expect(clippy::cast_possible_truncation)]
                        let nx = fx.round() as i32;
                        #[expect(clippy::cast_possible_truncation)]
                        let ny = fy.round() as i32;
                        if isfill {
                            poly_x.push(nx);
                            poly_y.push(ny);
                        } else {
                            draw_line_buf(
                                px,
                                sw,
                                sh,
                                ox,
                                oy,
                                cur_x + trans_x,
                                cur_y + trans_y,
                                nx + trans_x,
                                ny + trans_y,
                                &clip,
                                comp,
                                color,
                            );
                        }
                        cur_x = nx;
                        cur_y = ny;
                        ci += 4;
                    }
                }
                3 => {
                    if let (Some(&fx), Some(&fy)) = (coords.get(ci + 4), coords.get(ci + 5)) {
                        #[expect(clippy::cast_possible_truncation)]
                        let nx = fx.round() as i32;
                        #[expect(clippy::cast_possible_truncation)]
                        let ny = fy.round() as i32;
                        if isfill {
                            poly_x.push(nx);
                            poly_y.push(ny);
                        } else {
                            draw_line_buf(
                                px,
                                sw,
                                sh,
                                ox,
                                oy,
                                cur_x + trans_x,
                                cur_y + trans_y,
                                nx + trans_x,
                                ny + trans_y,
                                &clip,
                                comp,
                                color,
                            );
                        }
                        cur_x = nx;
                        cur_y = ny;
                        ci += 6;
                    }
                }
                4 => {
                    if isfill && poly_x.len() >= 3 {
                        fill_polygon_buf(
                            px,
                            sw,
                            sh,
                            ox,
                            oy,
                            &poly_x,
                            &poly_y,
                            poly_x.len(),
                            trans_x,
                            trans_y,
                            &clip,
                            comp,
                            color,
                        );
                        poly_x.clear();
                        poly_y.clear();
                    } else if !isfill {
                        draw_line_buf(
                            px,
                            sw,
                            sh,
                            ox,
                            oy,
                            cur_x + trans_x,
                            cur_y + trans_y,
                            start_x + trans_x,
                            start_y + trans_y,
                            &clip,
                            comp,
                            color,
                        );
                    }
                    cur_x = start_x;
                    cur_y = start_y;
                }
                _ => {}
            }
        }
        if isfill && poly_x.len() >= 3 {
            fill_polygon_buf(
                px,
                sw,
                sh,
                ox,
                oy,
                &poly_x,
                &poly_y,
                poly_x.len(),
                trans_x,
                trans_y,
                &clip,
                comp,
                color,
            );
        }
    });
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_gdi_renderer_null_surface_noops() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            dev_copy_area(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_line(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(5),
                    Value::Int(5),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_rect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(5),
                    Value::Int(5),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_fill_rect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(5),
                    Value::Int(5),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_round_rect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_fill_round_rect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_oval(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_fill_oval(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_arc(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(0),
                    Value::Int(90),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_fill_arc(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(10),
                    Value::Int(10),
                    Value::Int(0),
                    Value::Int(90),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_draw_poly(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::from(false),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_fill_poly(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_shape(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Object(None),
                    Value::from(false),
                ]),
            )?,
            None
        );
        Ok(())
    }
}
