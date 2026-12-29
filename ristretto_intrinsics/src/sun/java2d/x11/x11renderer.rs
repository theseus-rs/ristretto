use crate::sun::awt::display_state::{AwtDisplayState, SurfaceTarget};
use crate::sun::java2d::software::ClipRegion;
use ristretto_classfile::JAVA_8;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::JAVA_11;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

struct PixelCanvas<'a> {
    pixels: &'a mut [u32],
    width: u32,
    height: u32,
    offset_x: i32,
    offset_y: i32,
    color: u32,
    xor: bool,
    clip: Option<Arc<ClipRegion>>,
}

impl PixelCanvas<'_> {
    #[inline]
    fn clip_bounds(&self) -> (i32, i32, i32, i32) {
        let fb_w = self.width.cast_signed();
        let fb_h = self.height.cast_signed();
        if let Some(c) = &self.clip {
            let x0 = c.lox.saturating_add(self.offset_x).max(0);
            let y0 = c.loy.saturating_add(self.offset_y).max(0);
            let x1 = c.hix.saturating_add(self.offset_x).min(fb_w);
            let y1 = c.hiy.saturating_add(self.offset_y).min(fb_h);
            (x0, y0, x1, y1)
        } else {
            (0, 0, fb_w, fb_h)
        }
    }

    fn put_pixel(&mut self, x: i32, y: i32) {
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        if x < cx0 || y < cy0 || x >= cx1 || y >= cy1 {
            return;
        }
        if let Some(c) = &self.clip
            && c.rects.is_some()
            && !c.contains(x - self.offset_x, y - self.offset_y)
        {
            return;
        }
        let ux = usize::try_from(x).unwrap_or(usize::MAX);
        let uy = usize::try_from(y).unwrap_or(usize::MAX);
        let stride = self.width as usize;
        if let Some(slot) = self.pixels.get_mut(uy * stride + ux) {
            if self.xor {
                *slot = (*slot ^ (self.color & 0x00FF_FFFF)) | 0xFF00_0000;
            } else {
                *slot = self.color;
            }
        }
    }

    fn draw_line(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        let mut cx = x1 + self.offset_x;
        let mut cy = y1 + self.offset_y;
        let ex = x2 + self.offset_x;
        let ey = y2 + self.offset_y;
        let dx = (ex - cx).abs();
        let dy = -(ey - cy).abs();
        let sx = if cx < ex { 1 } else { -1 };
        let sy = if cy < ey { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            self.put_pixel(cx, cy);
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

    fn fill_fb_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let stride = self.width as usize;
        let col_start = usize::try_from(x0).unwrap_or(0);
        let col_end = usize::try_from(x1).unwrap_or(0);
        if self.xor {
            let xor_rgb = self.color & 0x00FF_FFFF;
            for py in y0..y1 {
                let row_base = usize::try_from(py).unwrap_or(0) * stride;
                if let Some(row) = self
                    .pixels
                    .get_mut(row_base + col_start..row_base + col_end)
                {
                    for slot in row {
                        *slot = (*slot ^ xor_rgb) | 0xFF00_0000;
                    }
                }
            }
        } else {
            for py in y0..y1 {
                let row_base = usize::try_from(py).unwrap_or(0) * stride;
                if let Some(row) = self
                    .pixels
                    .get_mut(row_base + col_start..row_base + col_end)
                {
                    row.fill(self.color);
                }
            }
        }
    }

    fn fill_rect(&mut self, x: i32, y: i32, rw: i32, rh: i32) {
        if rw <= 0 || rh <= 0 {
            return;
        }
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        if let Some(c) = self.clip.as_ref().filter(|c| c.rects.is_some()).cloned() {
            let ox = self.offset_x;
            let oy = self.offset_y;
            c.for_each_clipped_rect(
                x,
                y,
                x.saturating_add(rw),
                y.saturating_add(rh),
                |rx0, ry0, rx1, ry1| {
                    self.fill_fb_rect(
                        rx0.saturating_add(ox).max(cx0),
                        ry0.saturating_add(oy).max(cy0),
                        rx1.saturating_add(ox).min(cx1),
                        ry1.saturating_add(oy).min(cy1),
                    );
                },
            );
            return;
        }
        let x0 = x.saturating_add(self.offset_x).max(cx0);
        let y0 = y.saturating_add(self.offset_y).max(cy0);
        let x1 = x.saturating_add(self.offset_x).saturating_add(rw).min(cx1);
        let y1 = y.saturating_add(self.offset_y).saturating_add(rh).min(cy1);
        self.fill_fb_rect(x0, y0, x1, y1);
    }

    #[inline]
    fn fill_span(&mut self, x0: i32, x1_exclusive: i32, y: i32, clip: (i32, i32, i32, i32)) {
        let (cx0, cy0, cx1, cy1) = clip;
        let sy = y.saturating_add(self.offset_y);
        if sy < cy0 || sy >= cy1 {
            return;
        }
        if let Some(c) = self.clip.as_ref().filter(|c| c.rects.is_some()).cloned() {
            let ox = self.offset_x;
            c.for_each_clipped_rect(
                x0,
                y,
                x1_exclusive,
                y.saturating_add(1),
                |rx0, _, rx1, _| {
                    self.fill_fb_rect(
                        rx0.saturating_add(ox).max(cx0),
                        sy,
                        rx1.saturating_add(ox).min(cx1),
                        sy.saturating_add(1),
                    );
                },
            );
            return;
        }
        let sx0 = x0.saturating_add(self.offset_x).max(cx0);
        let sx1 = x1_exclusive.saturating_add(self.offset_x).min(cx1);
        if sx0 >= sx1 {
            return;
        }
        let stride = self.width as usize;
        let row_base = usize::try_from(sy).unwrap_or(0) * stride;
        let col_start = usize::try_from(sx0).unwrap_or(0);
        let col_end = usize::try_from(sx1).unwrap_or(0);
        if let Some(row) = self
            .pixels
            .get_mut(row_base + col_start..row_base + col_end)
        {
            if self.xor {
                let xor_rgb = self.color & 0x00FF_FFFF;
                for slot in row {
                    *slot = (*slot ^ xor_rgb) | 0xFF00_0000;
                }
            } else {
                row.fill(self.color);
            }
        }
    }

    fn fill_round_rect(&mut self, x: i32, y: i32, rw: i32, rh: i32, arc_w: i32, arc_h: i32) {
        if rw <= 0 || rh <= 0 {
            return;
        }
        let aw = arc_w.clamp(0, rw);
        let ah = arc_h.clamp(0, rh);
        if aw <= 1 || ah <= 1 {
            self.fill_rect(x, y, rw, rh);
            return;
        }
        let clip = self.clip_bounds();
        let rx = f64::from(aw) * 0.5;
        let ry = f64::from(ah) * 0.5;
        let top_cy = f64::from(y) + ry;
        let bot_cy = f64::from(y + rh) - ry;
        let left_cx = f64::from(x) + rx;
        let right_cx = f64::from(x + rw) - rx;
        #[expect(clippy::cast_possible_truncation)]
        let top_end = (y + (ry.ceil() as i32)).min(y + rh);
        #[expect(clippy::cast_possible_truncation)]
        let bot_start = (y + rh - (ry.ceil() as i32)).max(top_end);

        for py in y..top_end {
            let dy = (f64::from(py) + 0.5 - top_cy) / ry;
            let dy2 = dy * dy;
            if dy2 > 1.0 {
                continue;
            }
            let dx = (1.0 - dy2).sqrt() * rx;
            #[expect(clippy::cast_possible_truncation)]
            let sx0 = (left_cx - dx).ceil() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let sx1 = (right_cx + dx).floor() as i32 + 1;
            self.fill_span(sx0.max(x), sx1.min(x + rw), py, clip);
        }
        if top_end < bot_start {
            self.fill_rect(x, top_end, rw, bot_start - top_end);
        }
        for py in bot_start..(y + rh) {
            let dy = (f64::from(py) + 0.5 - bot_cy) / ry;
            let dy2 = dy * dy;
            if dy2 > 1.0 {
                continue;
            }
            let dx = (1.0 - dy2).sqrt() * rx;
            #[expect(clippy::cast_possible_truncation)]
            let sx0 = (left_cx - dx).ceil() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let sx1 = (right_cx + dx).floor() as i32 + 1;
            self.fill_span(sx0.max(x), sx1.min(x + rw), py, clip);
        }
    }

    fn draw_round_rect(&mut self, x: i32, y: i32, rw: i32, rh: i32, arc_w: i32, arc_h: i32) {
        if rw < 0 || rh < 0 {
            return;
        }
        let aw = arc_w.clamp(0, rw);
        let ah = arc_h.clamp(0, rh);
        if aw <= 1 || ah <= 1 {
            self.draw_line(x, y, x + rw, y);
            self.draw_line(x, y + rh, x + rw, y + rh);
            self.draw_line(x, y, x, y + rh);
            self.draw_line(x + rw, y, x + rw, y + rh);
            return;
        }
        let rx = f64::from(aw) * 0.5;
        let ry = f64::from(ah) * 0.5;
        #[expect(clippy::cast_possible_truncation)]
        let rxi = rx.round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let ryi = ry.round() as i32;
        // Straight segments between corner arcs.
        self.draw_line(x + rxi, y, x + rw - rxi, y);
        self.draw_line(x + rxi, y + rh, x + rw - rxi, y + rh);
        self.draw_line(x, y + ryi, x, y + rh - ryi);
        self.draw_line(x + rw, y + ryi, x + rw, y + rh - ryi);
        // 4 corner quarter-arcs.
        let left_cx = f64::from(x) + rx;
        let right_cx = f64::from(x + rw) - rx;
        let top_cy = f64::from(y) + ry;
        let bot_cy = f64::from(y + rh) - ry;
        let steps = i32::midpoint(aw, ah).max(8);
        for step in 0..=steps {
            let angle = std::f64::consts::FRAC_PI_2 * f64::from(step) / f64::from(steps);
            let dx = rx * angle.cos();
            let dy = ry * angle.sin();
            #[expect(clippy::cast_possible_truncation)]
            {
                self.put_pixel(
                    (left_cx - dx).round() as i32 + self.offset_x,
                    (top_cy - dy).round() as i32 + self.offset_y,
                );
                self.put_pixel(
                    (right_cx + dx).round() as i32 + self.offset_x,
                    (top_cy - dy).round() as i32 + self.offset_y,
                );
                self.put_pixel(
                    (left_cx - dx).round() as i32 + self.offset_x,
                    (bot_cy + dy).round() as i32 + self.offset_y,
                );
                self.put_pixel(
                    (right_cx + dx).round() as i32 + self.offset_x,
                    (bot_cy + dy).round() as i32 + self.offset_y,
                );
            }
        }
    }

    fn fill_ellipse(&mut self, x: i32, y: i32, ew: i32, eh: i32) {
        if ew <= 0 || eh <= 0 {
            return;
        }
        let clip = self.clip_bounds();
        let rx = f64::from(ew) * 0.5;
        let ry = f64::from(eh) * 0.5;
        let cx = f64::from(x) + rx;
        let cy = f64::from(y) + ry;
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
            self.fill_span(x0, x1.saturating_add(1), py, clip);
        }
    }

    fn draw_ellipse(&mut self, x: i32, y: i32, ew: i32, eh: i32) {
        if ew <= 0 || eh <= 0 {
            return;
        }
        let rx = f64::from(ew) * 0.5;
        let ry = f64::from(eh) * 0.5;
        let cx = f64::from(x) + rx;
        let cy = f64::from(y) + ry;
        let steps = ((ew + eh) * 2).max(16);
        for step in 0..steps {
            let angle = std::f64::consts::TAU * f64::from(step) / f64::from(steps);
            #[expect(clippy::cast_possible_truncation)]
            let px = rx.mul_add(angle.cos(), cx).round() as i32;
            #[expect(clippy::cast_possible_truncation)]
            let py = ry.mul_add(angle.sin(), cy).round() as i32;
            self.put_pixel(px + self.offset_x, py + self.offset_y);
        }
    }

    fn fill_polygon(&mut self, xs: &[i32], ys: &[i32], count: usize, trans_x: i32, trans_y: i32) {
        let Some(xs_slice) = xs.get(..count) else {
            return;
        };
        let Some(ys_slice) = ys.get(..count) else {
            return;
        };
        if count < 3 {
            return;
        }
        let clip = self.clip_bounds();
        let min_y = ys_slice.iter().copied().min().unwrap_or(0);
        let max_y = ys_slice.iter().copied().max().unwrap_or(0);
        let mut nodes = Vec::with_capacity(count);
        for py in min_y..=max_y {
            nodes.clear();
            let mut prev = count - 1;
            for curr in 0..count {
                let (Some(&yi), Some(&yj)) = (ys_slice.get(curr), ys_slice.get(prev)) else {
                    continue;
                };
                if (yi < py && yj >= py) || (yj < py && yi >= py) {
                    let (Some(&curr_x), Some(&prev_x)) = (xs_slice.get(curr), xs_slice.get(prev))
                    else {
                        continue;
                    };
                    let xi = f64::from(curr_x);
                    let xj = f64::from(prev_x);
                    let intersect_x =
                        (f64::from(py - yi) / f64::from(yj - yi)).mul_add(xj - xi, xi);
                    #[expect(clippy::cast_possible_truncation)]
                    nodes.push(intersect_x.round() as i32);
                }
                prev = curr;
            }
            nodes.sort_unstable();
            for &[start_x, end_x] in nodes.as_chunks::<2>().0 {
                self.fill_span(
                    start_x.saturating_add(trans_x),
                    end_x.saturating_add(trans_x).saturating_add(1),
                    py.saturating_add(trans_y),
                    clip,
                );
            }
        }
    }
}

type GcProps = (u32, bool, Option<Arc<ClipRegion>>);

fn gc_props(state: &AwtDisplayState, xgc: i64) -> GcProps {
    state
        .gcs
        .read()
        .get(&xgc)
        .map_or((0xFF_00_00_00, false, None), |g| {
            (g.foreground, g.xor_mode, g.clip.clone())
        })
}

fn with_canvas_dirty<V: ristretto_types::VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    p_xs_data: i64,
    xgc: i64,
    dirty: Option<Rect>,
    draw: impl FnOnce(&mut PixelCanvas<'_>),
) {
    let (color, xor, clip) = gc_props(state, xgc);
    if clip.as_ref().is_some_and(|c| c.is_empty()) {
        return;
    }
    let effective_dirty = match (dirty, &clip) {
        (Some(d), Some(c)) => {
            let x0 = d.x.max(c.lox);
            let y0 = d.y.max(c.loy);
            let x1 = d.x.saturating_add(d.width.cast_signed()).min(c.hix);
            let y1 = d.y.saturating_add(d.height.cast_signed()).min(c.hiy);
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            Some(Rect::new(
                x0,
                y0,
                (x1 - x0).cast_unsigned(),
                (y1 - y0).cast_unsigned(),
            ))
        }
        (Some(d), None) => Some(d),
        (None, Some(c)) => Some(Rect::new(
            c.lox,
            c.loy,
            c.hix.saturating_sub(c.lox).cast_unsigned(),
            c.hiy.saturating_sub(c.loy).cast_unsigned(),
        )),
        (None, None) => None,
    };
    let _ = state.with_surface_pixels_mut_rect(
        vm,
        p_xs_data,
        effective_dirty,
        |pixels, width, height, offset_x, offset_y| {
            let mut canvas = PixelCanvas {
                pixels,
                width,
                height,
                offset_x,
                offset_y,
                color,
                xor,
                clip,
            };
            draw(&mut canvas);
        },
    );
}

fn with_canvas<V: ristretto_types::VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    p_xs_data: i64,
    xgc: i64,
    draw: impl FnOnce(&mut PixelCanvas<'_>),
) {
    with_canvas_dirty(vm, state, p_xs_data, xgc, None, draw);
}

fn draw_line_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y2 = parameters.pop_int()?;
    let x2 = parameters.pop_int()?;
    let y1 = parameters.pop_int()?;
    let x1 = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let bx0 = x1.min(x2);
    let by0 = y1.min(y2);
    let dirty = Rect::new(
        bx0,
        by0,
        x1.abs_diff(x2).saturating_add(1),
        y1.abs_diff(y2).saturating_add(1),
    );
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.draw_line(x1, y1, x2, y2);
    });
    Ok(None)
}

fn draw_rect_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rh = parameters.pop_int()?;
    let rw = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if rw < 0 || rh < 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(
        x,
        y,
        rw.cast_unsigned().saturating_add(1),
        rh.cast_unsigned().saturating_add(1),
    );
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.draw_line(x, y, x + rw, y);
        canvas.draw_line(x, y + rh, x + rw, y + rh);
        canvas.draw_line(x, y, x, y + rh);
        canvas.draw_line(x + rw, y, x + rw, y + rh);
    });
    Ok(None)
}

fn fill_rect_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let rh = parameters.pop_int()?;
    let rw = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if rw <= 0 || rh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(x, y, rw.cast_unsigned(), rh.cast_unsigned());
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.fill_rect(x, y, rw, rh);
    });
    Ok(None)
}

fn draw_round_rect_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arc_h = parameters.pop_int()?;
    let arc_w = parameters.pop_int()?;
    let rh = parameters.pop_int()?;
    let rw = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if rw < 0 || rh < 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(
        x,
        y,
        rw.cast_unsigned().saturating_add(1),
        rh.cast_unsigned().saturating_add(1),
    );
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.draw_round_rect(x, y, rw, rh, arc_w, arc_h);
    });
    Ok(None)
}

fn fill_round_rect_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arc_h = parameters.pop_int()?;
    let arc_w = parameters.pop_int()?;
    let rh = parameters.pop_int()?;
    let rw = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if rw <= 0 || rh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(x, y, rw.cast_unsigned(), rh.cast_unsigned());
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.fill_round_rect(x, y, rw, rh, arc_w, arc_h);
    });
    Ok(None)
}

fn draw_oval_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let eh = parameters.pop_int()?;
    let ew = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if ew <= 0 || eh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(
        x,
        y,
        ew.cast_unsigned().saturating_add(1),
        eh.cast_unsigned().saturating_add(1),
    );
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.draw_ellipse(x, y, ew, eh);
    });
    Ok(None)
}

fn fill_oval_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let eh = parameters.pop_int()?;
    let ew = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if ew <= 0 || eh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(x, y, ew.cast_unsigned(), eh.cast_unsigned());
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.fill_ellipse(x, y, ew, eh);
    });
    Ok(None)
}

fn draw_arc_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _arc_angle = parameters.pop_int()?;
    let _start_angle = parameters.pop_int()?;
    let eh = parameters.pop_int()?;
    let ew = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if ew <= 0 || eh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(
        x,
        y,
        ew.cast_unsigned().saturating_add(1),
        eh.cast_unsigned().saturating_add(1),
    );
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.draw_ellipse(x, y, ew, eh);
    });
    Ok(None)
}

fn fill_arc_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _arc_angle = parameters.pop_int()?;
    let _start_angle = parameters.pop_int()?;
    let eh = parameters.pop_int()?;
    let ew = parameters.pop_int()?;
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if ew <= 0 || eh <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = Rect::new(x, y, ew.cast_unsigned(), eh.cast_unsigned());
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, Some(dirty), |canvas| {
        canvas.fill_ellipse(x, y, ew, eh);
    });
    Ok(None)
}

fn poly_dirty_rect(xs: &[i32], ys: &[i32], trans_x: i32, trans_y: i32) -> Option<Rect> {
    let (&x0, &y0) = (xs.first()?, ys.first()?);
    let (mut min_x, mut max_x) = (x0, x0);
    let (mut min_y, mut max_y) = (y0, y0);
    for (&x, &y) in xs.iter().zip(ys.iter()) {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    Some(Rect::new(
        min_x.saturating_add(trans_x),
        min_y.saturating_add(trans_y),
        min_x.abs_diff(max_x).saturating_add(1),
        min_y.abs_diff(max_y).saturating_add(1),
    ))
}

fn draw_poly_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_closed = parameters.pop_bool()?;
    let n_points = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let y_points = parameters.pop()?;
    let x_points = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if x_points.is_null() || y_points.is_null() || n_points < 2 {
        return Ok(None);
    }
    let xs = x_points.as_int_vec_ref()?;
    let ys = y_points.as_int_vec_ref()?;
    let count = n_points.min(xs.len()).min(ys.len());
    let (Some(xs_slice), Some(ys_slice)) = (xs.get(..count), ys.get(..count)) else {
        return Ok(None);
    };
    let dirty = poly_dirty_rect(xs_slice, ys_slice, trans_x, trans_y);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, dirty, |canvas| {
        for (x_pair, y_pair) in xs_slice.windows(2).zip(ys_slice.windows(2)) {
            if let (&[x0, x1], &[y0, y1]) = (x_pair, y_pair) {
                canvas.draw_line(x0 + trans_x, y0 + trans_y, x1 + trans_x, y1 + trans_y);
            }
        }
        if is_closed
            && count >= 2
            && let (Some(&first_x), Some(&last_x), Some(&first_y), Some(&last_y)) = (
                xs_slice.first(),
                xs_slice.last(),
                ys_slice.first(),
                ys_slice.last(),
            )
        {
            canvas.draw_line(
                last_x + trans_x,
                last_y + trans_y,
                first_x + trans_x,
                first_y + trans_y,
            );
        }
    });
    Ok(None)
}

fn fill_poly_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let n_points = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let y_points = parameters.pop()?;
    let x_points = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if x_points.is_null() || y_points.is_null() || n_points < 3 {
        return Ok(None);
    }
    let xs = x_points.as_int_vec_ref()?;
    let ys = y_points.as_int_vec_ref()?;
    let count = n_points.min(xs.len()).min(ys.len());
    let (Some(xs_slice), Some(ys_slice)) = (xs.get(..count), ys.get(..count)) else {
        return Ok(None);
    };
    let dirty = poly_dirty_rect(xs_slice, ys_slice, trans_x, trans_y);
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, dirty, |canvas| {
        canvas.fill_polygon(xs_slice, ys_slice, count, trans_x, trans_y);
    });
    Ok(None)
}

fn fill_spans_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let iterator = parameters.pop_long()?;
    let _si = parameters.pop()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let j2d = crate::sun::java2d::software::Java2DState::for_vm(vm.as_ref())?;
    let mut spans = Vec::new();
    if let Some(iter) = j2d.span_iterators.write().get_mut(&iterator) {
        while let Some(box_coords) = iter.next_span() {
            spans.push(box_coords);
        }
    }
    if !spans.is_empty() {
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for &[x0, y0, x1, y1] in &spans {
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        }
        let dirty = (min_x < max_x && min_y < max_y).then(|| {
            Rect::new(
                min_x.saturating_add(trans_x),
                min_y.saturating_add(trans_y),
                (max_x - min_x).cast_unsigned(),
                (max_y - min_y).cast_unsigned(),
            )
        });
        with_canvas_dirty(vm.as_ref(), &state, p_xs_data, xgc, dirty, |canvas| {
            for [x0, y0, x1, y1] in spans {
                canvas.fill_rect(x0 + trans_x, y0 + trans_y, x1 - x0, y1 - y0);
            }
        });
    }
    Ok(None)
}

fn render_path(
    canvas: &mut PixelCanvas<'_>,
    types: &[i8],
    coords: &[f32],
    num_types: usize,
    trans: (i32, i32),
    is_fill: bool,
) {
    let (trans_x, trans_y) = trans;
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
                if let (Some(&raw_x), Some(&raw_y)) = (coords.get(ci), coords.get(ci + 1)) {
                    #[expect(clippy::cast_possible_truncation)]
                    let x = raw_x.round() as i32;
                    #[expect(clippy::cast_possible_truncation)]
                    let y = raw_y.round() as i32;
                    cur_x = x;
                    cur_y = y;
                    start_x = x;
                    start_y = y;
                    if is_fill {
                        if poly_x.len() >= 3 {
                            canvas.fill_polygon(&poly_x, &poly_y, poly_x.len(), trans_x, trans_y);
                        }
                        poly_x.clear();
                        poly_y.clear();
                        poly_x.push(x);
                        poly_y.push(y);
                    }
                    ci += 2;
                }
            }
            1..=3 => {
                let step = usize::try_from(t).unwrap_or(1) * 2;
                if let (Some(&raw_x), Some(&raw_y)) =
                    (coords.get(ci + step - 2), coords.get(ci + step - 1))
                {
                    #[expect(clippy::cast_possible_truncation)]
                    let nx = raw_x.round() as i32;
                    #[expect(clippy::cast_possible_truncation)]
                    let ny = raw_y.round() as i32;
                    if is_fill {
                        poly_x.push(nx);
                        poly_y.push(ny);
                    } else {
                        canvas.draw_line(
                            cur_x + trans_x,
                            cur_y + trans_y,
                            nx + trans_x,
                            ny + trans_y,
                        );
                    }
                    cur_x = nx;
                    cur_y = ny;
                    ci += step;
                }
            }
            4 => {
                if is_fill && poly_x.len() >= 3 {
                    canvas.fill_polygon(&poly_x, &poly_y, poly_x.len(), trans_x, trans_y);
                    poly_x.clear();
                    poly_y.clear();
                } else if !is_fill {
                    canvas.draw_line(
                        cur_x + trans_x,
                        cur_y + trans_y,
                        start_x + trans_x,
                        start_y + trans_y,
                    );
                }
                cur_x = start_x;
                cur_y = start_y;
            }
            _ => {}
        }
    }
    if is_fill && poly_x.len() >= 3 {
        canvas.fill_polygon(&poly_x, &poly_y, poly_x.len(), trans_x, trans_y);
    }
}

fn do_path_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_fill = parameters.pop_bool()?;
    let path = parameters.pop()?;
    let trans_y = parameters.pop_int()?;
    let trans_x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _sg2d = parameters.pop()?;
    let _this = parameters.pop().ok();
    if path.is_null() {
        return Ok(None);
    }
    let (types, coords, num_types) = {
        let obj = path.as_object_ref()?;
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
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    with_canvas(vm.as_ref(), &state, p_xs_data, xgc, |canvas| {
        render_path(
            canvas,
            &types,
            &coords,
            num_types,
            (trans_x, trans_y),
            is_fill,
        );
    });
    Ok(None)
}

fn dev_copy_area_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dy = parameters.pop_int()?;
    let dx = parameters.pop_int()?;
    let h = parameters.pop_int()?;
    let w = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let xgc = parameters.pop_long()?;
    let p_xs_data = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if w <= 0 || h <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let gc_clip = state.gcs.read().get(&xgc).and_then(|g| g.clip.clone());
    if gc_clip.as_ref().is_some_and(|c| c.is_empty()) {
        return Ok(None);
    }
    let target = state.surfaces.read().get(&p_xs_data).copied();
    if let Some(target) = target {
        let drawable = match target {
            SurfaceTarget::Window { handle } => handle,
            SurfaceTarget::Pixmap { id } => id,
        };
        let dst_x = src_x.saturating_add(dx);
        let dst_y = src_y.saturating_add(dy);
        if let Some(c) = gc_clip {
            c.for_each_clipped_rect(
                dst_x,
                dst_y,
                dst_x.saturating_add(w),
                dst_y.saturating_add(h),
                |rx0, ry0, rx1, ry1| {
                    state.copy_drawable_area(
                        vm.as_ref(),
                        drawable,
                        drawable,
                        rx0.saturating_sub(dx),
                        ry0.saturating_sub(dy),
                        rx0,
                        ry0,
                        rx1 - rx0,
                        ry1 - ry0,
                    );
                },
            );
        } else {
            state.copy_drawable_area(
                vm.as_ref(),
                drawable,
                drawable,
                src_x,
                src_y,
                dst_x,
                dst_y,
                w,
                h,
            );
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDoPath(Lsun/java2d/SunGraphics2D;JJIILjava/awt/geom/Path2D$Float;Z)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_do_path<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    do_path_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawArc(JJIIIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_draw_arc<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_arc_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawLine(JJIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_draw_line<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_line_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawOval(JJIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_draw_oval<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_oval_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawPoly(JJII[I[IIZ)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_draw_poly<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_poly_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawRect(JJIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_draw_rect<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_rect_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawRoundRect(JJIIIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_draw_round_rect<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_round_rect_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillArc(JJIIIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_fill_arc<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_arc_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillOval(JJIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_fill_oval<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_oval_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillPoly(JJII[I[II)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_fill_poly<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_poly_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillRect(JJIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_fill_rect<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_rect_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillRoundRect(JJIIIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_fill_round_rect<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_round_rect_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillSpans(JJLsun/java2d/pipe/SpanIterator;JII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn x_fill_spans<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_spans_impl(&thread, parameters)
}

#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.devCopyArea(JJIIIIII)V",
    LessThanOrEqual(JAVA_8)
)]
pub fn dev_copy_area<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dev_copy_area_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDoPath(Lsun/java2d/SunGraphics2D;JJIILjava/awt/geom/Path2D$Float;Z)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdo_path_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    do_path_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawArc(JJIIIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdraw_arc_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_arc_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawLine(JJIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdraw_line_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_line_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawOval(JJIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdraw_oval_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_oval_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawPoly(JJII[I[IIZ)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdraw_poly_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_poly_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawRect(JJIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdraw_rect_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_rect_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XDrawRoundRect(JJIIIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xdraw_round_rect_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    draw_round_rect_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillArc(JJIIIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xfill_arc_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_arc_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillOval(JJIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xfill_oval_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_oval_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillPoly(JJII[I[II)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xfill_poly_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_poly_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillRect(JJIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xfill_rect_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_rect_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillRoundRect(JJIIIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xfill_round_rect_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_round_rect_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.XFillSpans(JJLsun/java2d/pipe/SpanIterator;JII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn xfill_spans_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    fill_spans_impl(&thread, parameters)
}

#[cfg(any(target_os = "linux", target_family = "wasm"))]
#[intrinsic_method(
    "sun/java2d/x11/X11Renderer.devCopyArea(JJIIIIII)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn dev_copy_area_linux_ge_v11<T: Thread + 'static>(
    thread: Arc<T>,
    parameters: Parameters,
) -> Result<Option<Value>> {
    dev_copy_area_impl(&thread, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::awt::display_state::X11GcState;
    use crate::sun::awt::display_state::test_support::headful_thread;
    use crate::sun::java2d::software::Java2DState;
    use ristretto_classloader::Reference;
    use ristretto_types::VM;

    fn make_int_array<V: VM + ?Sized>(vm: &V, vals: Vec<i32>) -> Value {
        Value::new_object(vm.garbage_collector(), Reference::from(vals))
    }

    #[expect(clippy::too_many_lines)]
    fn exercise_renderer_primitives<T: Thread + 'static>(
        thread: &Arc<T>,
        p_sd: i64,
        xgc: i64,
        xs: &Value,
        ys: &Value,
        path: &Value,
    ) -> Result<()> {
        let null = Value::Object(None);
        // Line, rect, fill rect (valid + negative/zero guards).
        x_draw_line(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(1),
                Value::Int(1),
                Value::Int(12),
                Value::Int(8),
            ]),
        )?;
        x_draw_rect(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(2),
                Value::Int(2),
                Value::Int(8),
                Value::Int(6),
            ]),
        )?;
        x_draw_rect(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(-1),
                Value::Int(5),
            ]),
        )?;
        x_fill_rect(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(3),
                Value::Int(3),
                Value::Int(6),
                Value::Int(5),
            ]),
        )?;
        x_fill_rect(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(5),
            ]),
        )?;

        // Round rects (arc <= 1 and arc > 1) and negative guards.
        for (aw, ah) in [(0, 0), (6, 6)] {
            x_draw_round_rect(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(14),
                    Value::Int(14),
                    Value::Int(aw),
                    Value::Int(ah),
                ]),
            )?;
            x_fill_round_rect(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(14),
                    Value::Int(14),
                    Value::Int(aw),
                    Value::Int(ah),
                ]),
            )?;
        }

        // Ovals and arcs.
        x_draw_oval(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(2),
                Value::Int(2),
                Value::Int(10),
                Value::Int(8),
            ]),
        )?;
        x_fill_oval(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(2),
                Value::Int(2),
                Value::Int(10),
                Value::Int(8),
            ]),
        )?;
        x_draw_arc(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(2),
                Value::Int(2),
                Value::Int(10),
                Value::Int(8),
                Value::Int(0),
                Value::Int(180),
            ]),
        )?;
        x_fill_arc(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(2),
                Value::Int(2),
                Value::Int(10),
                Value::Int(8),
                Value::Int(0),
                Value::Int(180),
            ]),
        )?;

        // Draw/fill polygons (open, closed, small/null).
        for closed in [false, true] {
            x_draw_poly(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    xs.clone(),
                    ys.clone(),
                    Value::Int(3),
                    Value::from(closed),
                ]),
            )?;
        }
        x_fill_poly(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(1),
                Value::Int(1),
                xs.clone(),
                ys.clone(),
                Value::Int(3),
            ]),
        )?;

        // Path stroke and fill.
        for is_fill in [false, true] {
            x_do_path(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(0),
                    Value::Int(0),
                    path.clone(),
                    Value::from(is_fill),
                ]),
            )?;
        }

        // Fill spans using a real ShapeSpanIterator in Java2DState.
        let vm = thread.vm()?;
        let j2d = Java2DState::for_vm(vm.as_ref())?;
        let iter_id = j2d.next_handle();
        let mut ssi = crate::sun::java2d::software::rasterizer::ShapeSpanIteratorState::default();
        ssi.move_to(2.0, 2.0);
        ssi.line_to(10.0, 2.0);
        ssi.line_to(10.0, 10.0);
        ssi.line_to(2.0, 10.0);
        ssi.close_path();
        ssi.path_done();
        j2d.span_iterators.write().insert(iter_id, ssi);
        x_fill_spans(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Long(p_sd),
                Value::Long(xgc),
                null.clone(),
                Value::Long(iter_id),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;

        // devCopyArea.
        dev_copy_area(
            thread.clone(),
            Parameters::new(vec![
                null,
                Value::Long(p_sd),
                Value::Long(xgc),
                Value::Int(1),
                Value::Int(1),
                Value::Int(6),
                Value::Int(6),
                Value::Int(4),
                Value::Int(4),
            ]),
        )?;
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_x11_renderer_modes_clips_and_v11_wrappers() -> Result<()> {
        let (vm, thread, _backend) = headful_thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let pix = state.create_pixmap(24, 24, 32);
        let p_sd = state.register_surface_for_drawable(pix);
        let xgc = state.next_handle();
        state.gcs.write().insert(
            xgc,
            X11GcState {
                drawable: pix,
                foreground: 0xFF_AA_BB_CC,
                background: 0xFF_00_00_00,
                xor_mode: false,
                xor_pixel: 0,
                clip: None,
            },
        );

        let xs = make_int_array(vm.as_ref(), vec![2, 14, 8]);
        let ys = make_int_array(vm.as_ref(), vec![2, 3, 14]);
        let path = vm.object("java/awt/geom/Path2D$Float", "", &[]).await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "moveTo(FF)V",
            &[path.clone(), Value::Float(2.0), Value::Float(2.0)],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "lineTo(FF)V",
            &[path.clone(), Value::Float(14.0), Value::Float(2.0)],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "quadTo(FFFF)V",
            &[
                path.clone(),
                Value::Float(14.0),
                Value::Float(10.0),
                Value::Float(8.0),
                Value::Float(14.0),
            ],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "curveTo(FFFFFF)V",
            &[
                path.clone(),
                Value::Float(4.0),
                Value::Float(14.0),
                Value::Float(2.0),
                Value::Float(10.0),
                Value::Float(2.0),
                Value::Float(6.0),
            ],
        )
        .await?;
        vm.invoke(
            "java/awt/geom/Path2D$Float",
            "closePath()V",
            std::slice::from_ref(&path),
        )
        .await?;

        // 1. Unclipped normal mode.
        exercise_renderer_primitives(&thread, p_sd, xgc, &xs, &ys, &path)?;

        // 2. XOR mode + multi-rect shape clip.
        if let Some(gc) = state.gcs.write().get_mut(&xgc) {
            gc.xor_mode = true;
            gc.clip = Some(Arc::new(ClipRegion {
                lox: 0,
                loy: 0,
                hix: 20,
                hiy: 20,
                rects: Some(vec![[0, 0, 10, 10], [8, 8, 20, 20]]),
            }));
        }
        exercise_renderer_primitives(&thread, p_sd, xgc, &xs, &ys, &path)?;

        // 3. Rectangular clip (no rects) and empty clip.
        if let Some(gc) = state.gcs.write().get_mut(&xgc) {
            gc.xor_mode = false;
            gc.clip = Some(Arc::new(ClipRegion {
                lox: 2,
                loy: 2,
                hix: 18,
                hiy: 18,
                rects: None,
            }));
        }
        exercise_renderer_primitives(&thread, p_sd, xgc, &xs, &ys, &path)?;
        if let Some(gc) = state.gcs.write().get_mut(&xgc) {
            gc.clip = Some(Arc::new(ClipRegion::empty()));
        }
        exercise_renderer_primitives(&thread, p_sd, xgc, &xs, &ys, &path)?;

        // 4. Exercise Linux >= JAVA_11 wrappers as well.
        #[cfg(any(target_os = "linux", target_family = "wasm"))]
        {
            if let Some(gc) = state.gcs.write().get_mut(&xgc) {
                gc.clip = None;
            }
            let null = Value::Object(None);
            xdo_path_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(0),
                    Value::Int(0),
                    null.clone(),
                    Value::from(false),
                ]),
            )?;
            xdraw_arc_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(6),
                    Value::Int(6),
                    Value::Int(0),
                    Value::Int(90),
                ]),
            )?;
            xdraw_line_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(5),
                    Value::Int(5),
                ]),
            )?;
            xdraw_oval_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(6),
                    Value::Int(6),
                ]),
            )?;
            xdraw_poly_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(0),
                    Value::Int(0),
                    xs.clone(),
                    ys.clone(),
                    Value::Int(3),
                    Value::from(true),
                ]),
            )?;
            xdraw_rect_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(5),
                    Value::Int(5),
                ]),
            )?;
            xdraw_round_rect_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(8),
                    Value::Int(8),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?;
            xfill_arc_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(6),
                    Value::Int(6),
                    Value::Int(0),
                    Value::Int(90),
                ]),
            )?;
            xfill_oval_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(6),
                    Value::Int(6),
                ]),
            )?;
            xfill_poly_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(0),
                    Value::Int(0),
                    xs,
                    ys,
                    Value::Int(3),
                ]),
            )?;
            xfill_rect_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?;
            xfill_round_rect_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Int(8),
                    Value::Int(8),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?;
            xfill_spans_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null.clone(),
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    null.clone(),
                    Value::Long(0),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?;
            dev_copy_area_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    null,
                    Value::Long(p_sd),
                    Value::Long(xgc),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                    Value::Int(2),
                    Value::Int(2),
                ]),
            )?;
        }

        let (_, _, snap) = state.snapshot_surface(vm.as_ref(), p_sd).expect("snap");
        assert!(snap.contains(&0xFF_AA_BB_CC));
        Ok(())
    }
}
