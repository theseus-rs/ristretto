use crate::sun::java2d::software::{ClipRegion, CompositeOp, Sg2dDrawContext, SurfaceDesc};
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

/// `OSXSurfaceData.fGraphicsStates` slot indices.
const K_CLIP_STATE_INDEX: usize = 5;
const K_CLIP_X_INDEX: usize = 9;
const K_CLIP_Y_INDEX: usize = 10;
const K_CLIP_WIDTH_INDEX: usize = 11;
const K_CLIP_HEIGHT_INDEX: usize = 12;
const K_CTM_A_INDEX: usize = 13;
const K_CTM_B_INDEX: usize = 14;
const K_CTM_C_INDEX: usize = 15;
const K_CTM_D_INDEX: usize = 16;
const K_CTM_TX_INDEX: usize = 17;
const K_CTM_TY_INDEX: usize = 18;
const K_COLOR_RGB_VALUE_INDEX: usize = 20;
const K_COMPOSITE_RULE_INDEX: usize = 37;
const K_COMPOSITE_VALUE_INDEX: usize = 38;
const K_CLIP_RECT: i32 = 0;

/// Extracted Quartz/OSXSurfaceData draw context.
#[derive(Clone, Debug)]
pub(crate) struct QuartzDrawState {
    pub color_argb: u32,
    pub composite: CompositeOp,
    pub clip: ClipRegion,
    pub ctm: [f64; 6],
}

impl Default for QuartzDrawState {
    fn default() -> Self {
        Self {
            color_argb: 0xFF00_0000,
            composite: CompositeOp::default(),
            clip: ClipRegion::unbounded(),
            ctm: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        }
    }
}

impl QuartzDrawState {
    #[inline]
    #[must_use]
    pub(crate) fn transform_point(&self, x: f64, y: f64) -> (f64, f64) {
        let tx = self.ctm[0].mul_add(x, self.ctm[2].mul_add(y, self.ctm[4]));
        let ty = self.ctm[1].mul_add(x, self.ctm[3].mul_add(y, self.ctm[5]));
        (tx, ty)
    }
}

fn read_ne_i32(bytes: &[u8], slot: usize) -> Option<i32> {
    let off = slot.checked_mul(4)?;
    let arr: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(i32::from_ne_bytes(arr))
}

fn read_ne_f32(bytes: &[u8], slot: usize) -> Option<f32> {
    read_ne_i32(bytes, slot).map(|bits| f32::from_bits(bits.cast_unsigned()))
}

fn apply_graphics_states_buffer(bytes: &[u8], state: &mut QuartzDrawState) {
    if bytes.len() < 40 * 4 {
        return;
    }
    if let Some(rgb) = read_ne_i32(bytes, K_COLOR_RGB_VALUE_INDEX)
        && rgb != 0
    {
        state.color_argb = rgb.cast_unsigned();
    }
    if let (Some(a), Some(b), Some(c), Some(d), Some(tx), Some(ty)) = (
        read_ne_f32(bytes, K_CTM_A_INDEX),
        read_ne_f32(bytes, K_CTM_B_INDEX),
        read_ne_f32(bytes, K_CTM_C_INDEX),
        read_ne_f32(bytes, K_CTM_D_INDEX),
        read_ne_f32(bytes, K_CTM_TX_INDEX),
        read_ne_f32(bytes, K_CTM_TY_INDEX),
    ) && (a != 0.0 || b != 0.0 || c != 0.0 || d != 0.0)
    {
        state.ctm = [
            f64::from(a),
            f64::from(b),
            f64::from(c),
            f64::from(d),
            f64::from(tx),
            f64::from(ty),
        ];
    }
    if let (Some(rule), Some(alpha)) = (
        read_ne_i32(bytes, K_COMPOSITE_RULE_INDEX),
        read_ne_f32(bytes, K_COMPOSITE_VALUE_INDEX),
    ) && (1..=12).contains(&rule)
        && !matches!(state.composite, CompositeOp::Xor { .. })
    {
        state.composite = CompositeOp::Alpha {
            rule,
            extra_alpha: alpha.clamp(0.0, 1.0),
        };
    }
    if read_ne_i32(bytes, K_CLIP_STATE_INDEX) == Some(K_CLIP_RECT)
        && let (Some(cx), Some(cy), Some(cw), Some(ch)) = (
            read_ne_f32(bytes, K_CLIP_X_INDEX),
            read_ne_f32(bytes, K_CLIP_Y_INDEX),
            read_ne_f32(bytes, K_CLIP_WIDTH_INDEX),
            read_ne_f32(bytes, K_CLIP_HEIGHT_INDEX),
        )
        && cw > 0.0
        && ch > 0.0
    {
        #[expect(clippy::cast_possible_truncation)]
        let lox = cx.floor() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let loy = cy.floor() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let hix = (cx + cw).ceil() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let hiy = (cy + ch).ceil() as i32;
        state.clip = ClipRegion {
            lox: state.clip.lox.max(lox),
            loy: state.clip.loy.max(loy),
            hix: state.clip.hix.min(hix),
            hiy: state.clip.hiy.min(hiy),
            rects: state.clip.rects.clone(),
        };
    }
}

/// Reads drawing state (color, composite, clip, CTM) from an `OSXSurfaceData` instance.
pub(crate) fn extract_quartz_state<V: VM + ?Sized>(
    vm: &V,
    s_data: &Value,
) -> Result<QuartzDrawState> {
    let mut state = QuartzDrawState::default();
    if s_data.is_null() {
        return Ok(state);
    }

    let (sg2d, f_states_buf, p_data) = {
        let obj = s_data.as_object_ref()?;
        let sg2d = obj.value("sg2dCurrent").unwrap_or(Value::Object(None));
        let f_states = obj.value("fGraphicsStates").unwrap_or(Value::Object(None));
        let p_data = obj
            .value("pData")
            .ok()
            .and_then(|v| v.as_i64().ok())
            .unwrap_or(0);
        (sg2d, f_states, p_data)
    };

    if !sg2d.is_null()
        && let Ok(ctx) = Sg2dDrawContext::from_sg2d(&sg2d, None)
    {
        state.color_argb = ctx.color_argb;
        state.composite = ctx.composite;
        state.clip = ctx.clip;
    }

    let gs_buf = if !f_states_buf.is_null() {
        f_states_buf
    } else if p_data != 0
        && let Some(mac) = MacOsAwtState::try_for_vm(vm)
        && let Some(entry) = mac.osx_surfaces.read().get(&p_data)
    {
        entry.graphics_states.clone()
    } else {
        Value::Object(None)
    };

    if !gs_buf.is_null()
        && let Ok(obj) = gs_buf.as_object_ref()
        && let Ok(addr) = obj.value("address").and_then(|v| v.as_i64())
        && addr != 0
    {
        let bytes = vm.native_memory().read_bytes(addr, 50 * 4);
        apply_graphics_states_buffer(&bytes, &mut state);
    }

    Ok(state)
}

#[expect(clippy::cast_possible_truncation)]
fn to_i32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

fn draw_line_seg(
    plot: &mut impl FnMut(i32, i32),
    q: &QuartzDrawState,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
) {
    let (tx0, ty0) = q.transform_point(x0, y0);
    let (tx1, ty1) = q.transform_point(x1, y1);
    let mut cx = to_i32(tx0);
    let mut cy = to_i32(ty0);
    let ex = to_i32(tx1);
    let ey = to_i32(ty1);
    let dx = (ex - cx).abs();
    let dy = -(ey - cy).abs();
    let sx = if cx < ex { 1 } else { -1 };
    let sy = if cy < ey { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        plot(cx, cy);
        if cx == ex && cy == ey {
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

fn stroke_polyline(
    plot: &mut impl FnMut(i32, i32),
    q: &QuartzDrawState,
    pts: &[(f64, f64)],
    closed: bool,
) {
    for win in pts.windows(2) {
        if let [p0, p1] = *win {
            draw_line_seg(plot, q, p0.0, p0.1, p1.0, p1.1);
        }
    }
    if closed
        && pts.len() >= 2
        && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
    {
        draw_line_seg(plot, q, last.0, last.1, first.0, first.1);
    }
}

fn fill_polygon_pts(
    plot: &mut impl FnMut(i32, i32),
    width: i32,
    height: i32,
    q: &QuartzDrawState,
    pts: &[(f64, f64)],
) {
    let n = pts.len();
    if n < 3 {
        return;
    }
    let transformed: Vec<(f64, f64)> = pts
        .iter()
        .map(|&(px, py)| q.transform_point(px, py))
        .collect();
    let Some(&last_pt) = transformed.last() else {
        return;
    };
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(_, py) in &transformed {
        min_y = min_y.min(py);
        max_y = max_y.max(py);
    }
    let y_start = to_i32(min_y.floor()).max(0).max(q.clip.loy);
    let y_end = to_i32(max_y.ceil())
        .min(height - 1)
        .min(q.clip.hiy.saturating_sub(1));
    if y_start > y_end {
        return;
    }
    let mut nodes = Vec::with_capacity(n);
    for py in y_start..=y_end {
        let fy = f64::from(py) + 0.5;
        nodes.clear();
        let mut prev = last_pt;
        for &(xi, yi) in &transformed {
            let (xj, yj) = prev;
            if (yi <= fy && yj > fy) || (yj <= fy && yi > fy) {
                let x = ((fy - yi) / (yj - yi)).mul_add(xj - xi, xi);
                nodes.push(x);
            }
            prev = (xi, yi);
        }
        nodes.sort_by(f64::total_cmp);
        let (pairs, _) = nodes.as_chunks::<2>();
        for &[n0, n1] in pairs {
            let x0 = to_i32(n0.ceil()).max(0).max(q.clip.lox);
            let x1 = to_i32(n1.floor())
                .min(width - 1)
                .min(q.clip.hix.saturating_sub(1));
            for px in x0..=x1 {
                plot(px, py);
            }
        }
    }
}

fn read_float_buffer<V: VM + ?Sized>(vm: &V, buf: &Value, max_len: usize) -> Vec<f32> {
    if buf.is_null() {
        return Vec::new();
    }
    let Ok(obj) = buf.as_object_ref() else {
        return Vec::new();
    };
    if let Ok(hb) = obj.value("hb")
        && !hb.is_null()
        && let Ok(vec) = hb.as_float_vec_ref()
    {
        let off = usize::try_from(
            obj.value("offset")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0);
        return vec.iter().skip(off).take(max_len).copied().collect();
    }
    if let Ok(addr) = obj.value("address").and_then(|v| v.as_i64())
        && addr != 0
    {
        let limit = usize::try_from(
            obj.value("limit")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0)
        .min(max_len);
        let bytes = vm.native_memory().read_bytes(addr, limit * 4);
        let (chunks, _) = bytes.as_chunks::<4>();
        return chunks.iter().map(|&c| f32::from_ne_bytes(c)).collect();
    }
    Vec::new()
}

fn read_int_buffer<V: VM + ?Sized>(vm: &V, buf: &Value, max_len: usize) -> Vec<i32> {
    if buf.is_null() {
        return Vec::new();
    }
    let Ok(obj) = buf.as_object_ref() else {
        return Vec::new();
    };
    if let Ok(hb) = obj.value("hb")
        && !hb.is_null()
        && let Ok(vec) = hb.as_int_vec_ref()
    {
        let off = usize::try_from(
            obj.value("offset")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0);
        return vec.iter().skip(off).take(max_len).copied().collect();
    }
    if let Ok(addr) = obj.value("address").and_then(|v| v.as_i64())
        && addr != 0
    {
        let limit = usize::try_from(
            obj.value("limit")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0)
        .min(max_len);
        let bytes = vm.native_memory().read_bytes(addr, limit * 4);
        let (chunks, _) = bytes.as_chunks::<4>();
        return chunks.iter().map(|&c| i32::from_ne_bytes(c)).collect();
    }
    Vec::new()
}

#[intrinsic_method("sun/java2d/CRenderer.doArc(Lsun/java2d/SurfaceData;FFFFFFIZ)V", Any)]
pub fn do_arc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isfill = parameters.pop_bool()?;
    let arc_type = parameters.pop_int()?;
    let angle_extent = f64::from(parameters.pop_float()?);
    let angle_start = f64::from(parameters.pop_float()?);
    let height = f64::from(parameters.pop_float()?);
    let width = f64::from(parameters.pop_float()?);
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();
    if s_data.is_null() || width <= 0.0 || height <= 0.0 || angle_extent == 0.0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    let rx = width * 0.5;
    let ry = height * 0.5;
    let cx = x + rx;
    let cy = y + ry;
    let steps = to_i32((angle_extent.abs() / 3.0).ceil()).clamp(8, 256);
    let mut pts = Vec::with_capacity(usize::try_from(steps).unwrap_or(16) + 3);
    if isfill || arc_type == 2 {
        pts.push((cx, cy));
    }
    for i in 0..=steps {
        let deg = angle_extent.mul_add(f64::from(i) / f64::from(steps), angle_start);
        let rad = deg.to_radians();
        pts.push((rx.mul_add(rad.cos(), cx), (-ry).mul_add(rad.sin(), cy)));
    }
    desc.with_writer(|writer| {
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        if isfill {
            fill_polygon_pts(&mut plot, sw, sh, &q, &pts);
        } else {
            stroke_polyline(&mut plot, &q, &pts, arc_type == 1 || arc_type == 2);
        }
    })?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/CRenderer.doImage(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;ZZIIIIIIIIII)V",
    Any
)]
pub fn do_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dh = parameters.pop_int()?;
    let dw = parameters.pop_int()?;
    let dy = parameters.pop_int()?;
    let dx = parameters.pop_int()?;
    let sh = parameters.pop_int()?;
    let sw = parameters.pop_int()?;
    let sy = parameters.pop_int()?;
    let sx = parameters.pop_int()?;
    let _h = parameters.pop_int()?;
    let _w = parameters.pop_int()?;
    let flip_vertical = parameters.pop_bool()?;
    let flip_horizontal = parameters.pop_bool()?;
    let img = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();

    if s_data.is_null() || img.is_null() || dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(src_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &img)? else {
        return Ok(None);
    };
    let snap = src_desc.snapshot_argb()?;
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    let (tx, ty) = q.transform_point(f64::from(dx), f64::from(dy));
    let ox = to_i32(tx);
    let oy = to_i32(ty);

    dst_desc.with_writer(|writer| {
        for row in 0..dh {
            let py = oy.saturating_add(row);
            if py < 0 || py >= writer.height() {
                continue;
            }
            let src_row = if flip_vertical { dh - 1 - row } else { row };
            let scaled_y =
                i32::try_from(i64::from(src_row) * i64::from(sh) / i64::from(dh)).unwrap_or(0);
            let Ok(row_idx) = usize::try_from(sy.saturating_add(scaled_y)) else {
                continue;
            };
            if row_idx >= snap.height {
                continue;
            }
            for col in 0..dw {
                let px = ox.saturating_add(col);
                if px < 0 || px >= writer.width() || !q.clip.contains(px, py) {
                    continue;
                }
                let src_col = if flip_horizontal { dw - 1 - col } else { col };
                let scaled_x =
                    i32::try_from(i64::from(src_col) * i64::from(sw) / i64::from(dw)).unwrap_or(0);
                let Ok(col_idx) = usize::try_from(sx.saturating_add(scaled_x)) else {
                    continue;
                };
                if col_idx >= snap.width {
                    continue;
                }
                if let Some(&src_argb) = snap.pixels.get(row_idx * snap.width + col_idx) {
                    writer.blend_pixel(px, py, src_argb, q.composite, 255);
                }
            }
        }
    })?;
    Ok(None)
}

#[intrinsic_method("sun/java2d/CRenderer.doLine(Lsun/java2d/SurfaceData;FFFF)V", Any)]
pub fn do_line<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y2 = f64::from(parameters.pop_float()?);
    let x2 = f64::from(parameters.pop_float()?);
    let y1 = f64::from(parameters.pop_float()?);
    let x1 = f64::from(parameters.pop_float()?);
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();
    if s_data.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    desc.with_writer(|writer| {
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        draw_line_seg(&mut plot, &q, x1, y1, x2, y2);
    })?;
    Ok(None)
}

#[intrinsic_method("sun/java2d/CRenderer.doOval(Lsun/java2d/SurfaceData;FFFFZ)V", Any)]
pub fn do_oval<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isfill = parameters.pop_bool()?;
    let height = f64::from(parameters.pop_float()?);
    let width = f64::from(parameters.pop_float()?);
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();
    if s_data.is_null() || width <= 0.0 || height <= 0.0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    let rx = width * 0.5;
    let ry = height * 0.5;
    let cx = x + rx;
    let cy = y + ry;
    let steps = to_i32((width + height) * 1.5).clamp(24, 360);
    let mut pts = Vec::with_capacity(usize::try_from(steps).unwrap_or(24));
    for i in 0..steps {
        let a = std::f64::consts::TAU * f64::from(i) / f64::from(steps);
        pts.push((rx.mul_add(a.cos(), cx), ry.mul_add(a.sin(), cy)));
    }
    desc.with_writer(|writer| {
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        if isfill {
            fill_polygon_pts(&mut plot, sw, sh, &q, &pts);
        } else {
            stroke_polyline(&mut plot, &q, &pts, true);
        }
    })?;
    Ok(None)
}

#[intrinsic_method("sun/java2d/CRenderer.doPoly(Lsun/java2d/SurfaceData;[I[IIZZ)V", Any)]
pub fn do_poly<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isfill = parameters.pop_bool()?;
    let ispolygon = parameters.pop_bool()?;
    let npoints = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let ypoints = parameters.pop()?;
    let xpoints = parameters.pop()?;
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();
    if s_data.is_null() || xpoints.is_null() || ypoints.is_null() || npoints < 2 {
        return Ok(None);
    }
    let xs = xpoints.as_int_vec_ref()?.to_vec();
    let ys = ypoints.as_int_vec_ref()?.to_vec();
    let pts: Vec<(f64, f64)> = xs
        .iter()
        .zip(ys.iter())
        .take(npoints)
        .map(|(&px, &py)| (f64::from(px), f64::from(py)))
        .collect();

    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    desc.with_writer(|writer| {
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        if isfill {
            fill_polygon_pts(&mut plot, sw, sh, &q, &pts);
        } else {
            stroke_polyline(&mut plot, &q, &pts, ispolygon);
        }
    })?;
    Ok(None)
}

#[intrinsic_method("sun/java2d/CRenderer.doRect(Lsun/java2d/SurfaceData;FFFFZ)V", Any)]
pub fn do_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isfill = parameters.pop_bool()?;
    let height = f64::from(parameters.pop_float()?);
    let width = f64::from(parameters.pop_float()?);
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();
    if s_data.is_null() || width < 0.0 || height < 0.0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    desc.with_writer(|writer| {
        if isfill && q.ctm[1].abs() < 1e-6 && q.ctm[2].abs() < 1e-6 {
            let (tx0, ty0) = q.transform_point(x, y);
            let (tx1, ty1) = q.transform_point(x + width, y + height);
            let x0 = to_i32(tx0.min(tx1));
            let y0 = to_i32(ty0.min(ty1));
            let x1 = to_i32(tx0.max(tx1));
            let y1 = to_i32(ty0.max(ty1));
            writer.fill_rect_clipped(
                &q.clip,
                x0,
                y0,
                x1.saturating_sub(x0),
                y1.saturating_sub(y0),
                q.color_argb,
                q.composite,
            );
            return;
        }
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        if isfill {
            let pts = [
                (x, y),
                (x + width, y),
                (x + width, y + height),
                (x, y + height),
            ];
            fill_polygon_pts(&mut plot, sw, sh, &q, &pts);
        } else {
            draw_line_seg(&mut plot, &q, x, y, x + width, y);
            draw_line_seg(&mut plot, &q, x + width, y, x + width, y + height);
            draw_line_seg(&mut plot, &q, x + width, y + height, x, y + height);
            draw_line_seg(&mut plot, &q, x, y + height, x, y);
        }
    })?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/CRenderer.doRoundRect(Lsun/java2d/SurfaceData;FFFFFFZ)V",
    Any
)]
pub fn do_round_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let isfill = parameters.pop_bool()?;
    let arc_h = f64::from(parameters.pop_float()?).max(0.0);
    let arc_w = f64::from(parameters.pop_float()?).max(0.0);
    let height = f64::from(parameters.pop_float()?);
    let width = f64::from(parameters.pop_float()?);
    let y = f64::from(parameters.pop_float()?);
    let x = f64::from(parameters.pop_float()?);
    let s_data = parameters.pop()?;
    let _this = parameters.pop().ok();
    if s_data.is_null() || width <= 0.0 || height <= 0.0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &s_data)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &s_data)?;
    let rx = (arc_w * 0.5).min(width * 0.5);
    let ry = (arc_h * 0.5).min(height * 0.5);
    let segs = 8i32;
    let corners = [
        (x + width - rx, y + ry, -std::f64::consts::FRAC_PI_2, 0.0),
        (
            x + width - rx,
            y + height - ry,
            0.0,
            std::f64::consts::FRAC_PI_2,
        ),
        (
            x + rx,
            y + height - ry,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::PI,
        ),
        (
            x + rx,
            y + ry,
            std::f64::consts::PI,
            std::f64::consts::PI + std::f64::consts::FRAC_PI_2,
        ),
    ];
    let mut pts = Vec::with_capacity(4 * 9);
    for (cx, cy, a0, a1) in corners {
        for i in 0..=segs {
            let a = (a1 - a0).mul_add(f64::from(i) / f64::from(segs), a0);
            pts.push((rx.mul_add(a.cos(), cx), ry.mul_add(a.sin(), cy)));
        }
    }
    desc.with_writer(|writer| {
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        if isfill {
            fill_polygon_pts(&mut plot, sw, sh, &q, &pts);
        } else {
            stroke_polyline(&mut plot, &q, &pts, true);
        }
    })?;
    Ok(None)
}

fn eval_quad(p0: (f64, f64), c1: (f64, f64), p2: (f64, f64), t: f64) -> (f64, f64) {
    let inv = 1.0 - t;
    let w0 = inv * inv;
    let w1 = 2.0 * inv * t;
    let w2 = t * t;
    (
        w0.mul_add(p0.0, w1.mul_add(c1.0, w2 * p2.0)),
        w0.mul_add(p0.1, w1.mul_add(c1.1, w2 * p2.1)),
    )
}

fn eval_cubic(
    p0: (f64, f64),
    c1: (f64, f64),
    c2: (f64, f64),
    p3: (f64, f64),
    t: f64,
) -> (f64, f64) {
    let inv = 1.0 - t;
    let w0 = inv * inv * inv;
    let w1 = 3.0 * inv * inv * t;
    let w2 = 3.0 * inv * t * t;
    let w3 = t * t * t;
    (
        w0.mul_add(p0.0, w1.mul_add(c1.0, w2.mul_add(c2.0, w3 * p3.0))),
        w0.mul_add(p0.1, w1.mul_add(c1.1, w2.mul_add(c2.1, w3 * p3.1))),
    )
}

#[intrinsic_method(
    "sun/java2d/CRenderer.doShape(Lsun/java2d/SurfaceData;ILjava/nio/FloatBuffer;Ljava/nio/IntBuffer;IZZ)V",
    Any
)]
#[expect(clippy::too_many_lines)]
pub fn do_shape<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _should_apply_offset = parameters.pop_bool()?;
    let isfill = parameters.pop_bool()?;
    let _winding_rule = parameters.pop_int()?;
    let j_int_types = parameters.pop()?;
    let j_float_coordinates = parameters.pop()?;
    let length = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let jsurfacedata = parameters.pop()?;
    let _this = parameters.pop().ok();

    if jsurfacedata.is_null()
        || length == 0
        || j_int_types.is_null()
        || j_float_coordinates.is_null()
    {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &jsurfacedata)? else {
        return Ok(None);
    };
    let q = extract_quartz_state(vm.as_ref(), &jsurfacedata)?;
    let types = read_int_buffer(vm.as_ref(), &j_int_types, length);
    let coords = read_float_buffer(vm.as_ref(), &j_float_coordinates, length.saturating_mul(6));

    desc.with_writer(|writer| {
        let (sw, sh) = (writer.width(), writer.height());
        let mut plot = |px: i32, py: i32| {
            if px >= 0 && py >= 0 && px < sw && py < sh && q.clip.contains(px, py) {
                writer.blend_pixel(px, py, q.color_argb, q.composite, 255);
            }
        };
        let mut ci = 0usize;
        let mut cur = (0.0f64, 0.0f64);
        let mut start = (0.0f64, 0.0f64);
        let mut poly: Vec<(f64, f64)> = Vec::new();
        for &seg_type in types.iter().take(length) {
            match seg_type {
                0 => {
                    // SEG_MOVETO
                    if let Some(&[x0, y0]) = coords.get(ci..ci.saturating_add(2)) {
                        if isfill && poly.len() >= 3 {
                            fill_polygon_pts(&mut plot, sw, sh, &q, &poly);
                        }
                        poly.clear();
                        cur = (f64::from(x0), f64::from(y0));
                        start = cur;
                        poly.push(cur);
                        ci += 2;
                    }
                }
                1 => {
                    // SEG_LINETO
                    if let Some(&[x1, y1]) = coords.get(ci..ci.saturating_add(2)) {
                        let next = (f64::from(x1), f64::from(y1));
                        if isfill {
                            poly.push(next);
                        } else {
                            draw_line_seg(&mut plot, &q, cur.0, cur.1, next.0, next.1);
                        }
                        cur = next;
                        ci += 2;
                    }
                }
                2 => {
                    // SEG_QUADTO
                    if let Some(&[c1x, c1y, p2x, p2y]) = coords.get(ci..ci.saturating_add(4)) {
                        let c1 = (f64::from(c1x), f64::from(c1y));
                        let p2 = (f64::from(p2x), f64::from(p2y));
                        let steps = 8;
                        let mut prev = cur;
                        for s in 1..=steps {
                            let next = eval_quad(cur, c1, p2, f64::from(s) / f64::from(steps));
                            if isfill {
                                poly.push(next);
                            } else {
                                draw_line_seg(&mut plot, &q, prev.0, prev.1, next.0, next.1);
                            }
                            prev = next;
                        }
                        cur = p2;
                        ci += 4;
                    }
                }
                3 => {
                    // SEG_CUBICTO
                    if let Some(&[c1x, c1y, c2x, c2y, p3x, p3y]) =
                        coords.get(ci..ci.saturating_add(6))
                    {
                        let c1 = (f64::from(c1x), f64::from(c1y));
                        let c2 = (f64::from(c2x), f64::from(c2y));
                        let p3 = (f64::from(p3x), f64::from(p3y));
                        let steps = 12;
                        let mut prev = cur;
                        for s in 1..=steps {
                            let next = eval_cubic(cur, c1, c2, p3, f64::from(s) / f64::from(steps));
                            if isfill {
                                poly.push(next);
                            } else {
                                draw_line_seg(&mut plot, &q, prev.0, prev.1, next.0, next.1);
                            }
                            prev = next;
                        }
                        cur = p3;
                        ci += 6;
                    }
                }
                4 => {
                    // SEG_CLOSE
                    if isfill && poly.len() >= 3 {
                        fill_polygon_pts(&mut plot, sw, sh, &q, &poly);
                    } else if !isfill {
                        draw_line_seg(&mut plot, &q, cur.0, cur.1, start.0, start.1);
                    }
                    poly.clear();
                    cur = start;
                }
                _ => {}
            }
        }
        if isfill && poly.len() >= 3 {
            fill_polygon_pts(&mut plot, sw, sh, &q, &poly);
        }
    })?;
    Ok(None)
}

#[intrinsic_method("sun/java2d/CRenderer.init()V", Any)]
pub fn init<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_crenderer_null_safe() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            do_line(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Float(0.0),
                    Value::Float(0.0),
                    Value::Float(10.0),
                    Value::Float(10.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_rect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Float(0.0),
                    Value::Float(0.0),
                    Value::Float(10.0),
                    Value::Float(10.0),
                    Value::from(true),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_round_rect(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Float(0.0),
                    Value::Float(0.0),
                    Value::Float(10.0),
                    Value::Float(10.0),
                    Value::Float(4.0),
                    Value::Float(4.0),
                    Value::from(true),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_oval(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Float(0.0),
                    Value::Float(0.0),
                    Value::Float(10.0),
                    Value::Float(10.0),
                    Value::from(false),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_arc(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Float(0.0),
                    Value::Float(0.0),
                    Value::Float(10.0),
                    Value::Float(10.0),
                    Value::Float(0.0),
                    Value::Float(90.0),
                    Value::Int(0),
                    Value::from(false),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_poly(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::from(false),
                    Value::from(false),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_shape(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(0),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(0),
                    Value::from(false),
                    Value::from(false),
                ]),
            )?,
            None
        );
        assert_eq!(
            do_image(
                thread,
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::from(false),
                    Value::from(false),
                    Value::Int(0),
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
            )?,
            None
        );
        Ok(())
    }
}
