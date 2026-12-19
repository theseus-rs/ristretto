//! Pure-Rust scanline polygon/path rasterizer, Bresenham line drawer, anti-aliased
//! parallelogram coverage evaluator, and image resampling filters for headless `Java2D`.

#![forbid(unsafe_code)]

/// Winding rule constants matching `java.awt.geom.PathIterator`.
pub(crate) const WIND_EVEN_ODD: i32 = 0;
pub(crate) const WIND_NON_ZERO: i32 = 1;

/// Segment type constants matching `java.awt.geom.PathIterator`.
pub(crate) const SEG_MOVETO: i32 = 0;
pub(crate) const SEG_LINETO: i32 = 1;
pub(crate) const SEG_QUADTO: i32 = 2;
pub(crate) const SEG_CUBICTO: i32 = 3;
pub(crate) const SEG_CLOSE: i32 = 4;

/// Interpolation type constants matching `java.awt.image.AffineTransformOp`.
pub(crate) const INTERP_NEAREST: i32 = 1;
pub(crate) const INTERP_BILINEAR: i32 = 2;
pub(crate) const INTERP_BICUBIC: i32 = 3;

const MAX_SUBDIV_DEPTH: u8 = 10;
const FLATNESS_SQ: f32 = 0.0625; // 0.25^2 px

/// Non-horizontal directed polygon edge with `y0 < y1`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Edge {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub dir: i32,
}

#[derive(Clone, Copy)]
struct ActiveEdge {
    x0: f32,
    y0: f32,
    y1: f32,
    inv_slope: f32,
    dir: i32,
}

/// Stateful path-to-span scanline converter backing `sun.java2d.pipe.ShapeSpanIterator`,
/// `FillPath`, `FillParallelogram`, and `JulesPathBuf`.
#[expect(clippy::struct_excessive_bools)]
#[derive(Clone, Debug)]
pub(crate) struct ShapeSpanIteratorState {
    pub rule: i32,
    pub normalize: bool,
    pub clip_lo_x: i32,
    pub clip_lo_y: i32,
    pub clip_hi_x: i32,
    pub clip_hi_y: i32,
    pub has_clip: bool,
    cur_x: f32,
    cur_y: f32,
    start_x: f32,
    start_y: f32,
    has_subpath: bool,
    pub edges: Vec<Edge>,
    built: bool,
    pub bounds: [i32; 4],
    pub spans: Vec<[i32; 4]>,
    pub cursor: usize,
}

impl Default for ShapeSpanIteratorState {
    fn default() -> Self {
        Self {
            rule: WIND_NON_ZERO,
            normalize: false,
            clip_lo_x: i32::MIN,
            clip_lo_y: i32::MIN,
            clip_hi_x: i32::MAX,
            clip_hi_y: i32::MAX,
            has_clip: false,
            cur_x: 0.0,
            cur_y: 0.0,
            start_x: 0.0,
            start_y: 0.0,
            has_subpath: false,
            edges: Vec::new(),
            built: false,
            bounds: [0; 4],
            spans: Vec::new(),
            cursor: 0,
        }
    }
}

impl ShapeSpanIteratorState {
    pub(crate) fn set_clip_box(&mut self, lox: i32, loy: i32, hix: i32, hiy: i32) {
        self.clip_lo_x = lox;
        self.clip_lo_y = loy;
        self.clip_hi_x = hix;
        self.clip_hi_y = hiy;
        self.has_clip = true;
        self.built = false;
    }

    pub(crate) fn intersect_clip_box(&mut self, lox: i32, loy: i32, hix: i32, hiy: i32) {
        if self.has_clip {
            self.clip_lo_x = self.clip_lo_x.max(lox);
            self.clip_lo_y = self.clip_lo_y.max(loy);
            self.clip_hi_x = self.clip_hi_x.min(hix);
            self.clip_hi_y = self.clip_hi_y.min(hiy);
        } else {
            self.set_clip_box(lox, loy, hix, hiy);
        }
        self.built = false;
    }

    #[inline]
    fn norm_coord(&self, v: f32) -> f32 {
        if self.normalize {
            (v + 0.25).floor() + 0.25
        } else {
            v
        }
    }

    fn push_edge(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return;
        }
        if (y1 - y0).abs() < 1e-6 {
            return;
        }
        if y0 < y1 {
            self.edges.push(Edge {
                x0,
                y0,
                x1,
                y1,
                dir: 1,
            });
        } else {
            self.edges.push(Edge {
                x0: x1,
                y0: y1,
                x1: x0,
                y1: y0,
                dir: -1,
            });
        }
    }

    pub(crate) fn move_to(&mut self, x: f32, y: f32) {
        if self.has_subpath {
            self.close_path();
        }
        let nx = self.norm_coord(x);
        let ny = self.norm_coord(y);
        self.cur_x = nx;
        self.cur_y = ny;
        self.start_x = nx;
        self.start_y = ny;
        self.has_subpath = true;
        self.built = false;
    }

    pub(crate) fn line_to(&mut self, x: f32, y: f32) {
        let nx = self.norm_coord(x);
        let ny = self.norm_coord(y);
        if !self.has_subpath {
            self.move_to(x, y);
            return;
        }
        self.push_edge(self.cur_x, self.cur_y, nx, ny);
        self.cur_x = nx;
        self.cur_y = ny;
        self.built = false;
    }

    pub(crate) fn quad_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32) {
        let nx1 = self.norm_coord(x1);
        let ny1 = self.norm_coord(y1);
        let nx2 = self.norm_coord(x2);
        let ny2 = self.norm_coord(y2);
        let (x0, y0) = (self.cur_x, self.cur_y);
        let mut pts = Vec::new();
        flatten_quad(x0, y0, nx1, ny1, nx2, ny2, 0, &mut pts);
        for (px, py) in pts {
            self.push_edge(self.cur_x, self.cur_y, px, py);
            self.cur_x = px;
            self.cur_y = py;
        }
        self.built = false;
    }

    pub(crate) fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x3: f32, y3: f32) {
        let nx1 = self.norm_coord(x1);
        let ny1 = self.norm_coord(y1);
        let nx2 = self.norm_coord(x2);
        let ny2 = self.norm_coord(y2);
        let nx3 = self.norm_coord(x3);
        let ny3 = self.norm_coord(y3);
        let (x0, y0) = (self.cur_x, self.cur_y);
        let mut pts = Vec::new();
        flatten_cubic(x0, y0, nx1, ny1, nx2, ny2, nx3, ny3, 0, &mut pts);
        for (px, py) in pts {
            self.push_edge(self.cur_x, self.cur_y, px, py);
            self.cur_x = px;
            self.cur_y = py;
        }
        self.built = false;
    }

    pub(crate) fn close_path(&mut self) {
        if self.has_subpath
            && ((self.cur_x - self.start_x).abs() > 1e-6
                || (self.cur_y - self.start_y).abs() > 1e-6)
        {
            self.push_edge(self.cur_x, self.cur_y, self.start_x, self.start_y);
        }
        self.cur_x = self.start_x;
        self.cur_y = self.start_y;
        self.has_subpath = false;
        self.built = false;
    }

    pub(crate) fn path_done(&mut self) {
        if self.has_subpath {
            self.close_path();
        }
        self.build_spans();
    }

    pub(crate) fn ensure_built(&mut self) {
        if !self.built {
            self.path_done();
        }
    }

    #[expect(clippy::too_many_lines)]
    fn build_spans(&mut self) {
        self.built = true;
        self.spans.clear();
        self.cursor = 0;
        self.bounds = [0, 0, 0, 0];

        if self.edges.is_empty() {
            return;
        }
        if self.has_clip && (self.clip_lo_x >= self.clip_hi_x || self.clip_lo_y >= self.clip_hi_y) {
            return;
        }

        let mut min_y_f = f32::INFINITY;
        let mut max_y_f = f32::NEG_INFINITY;
        for e in &self.edges {
            min_y_f = min_y_f.min(e.y0);
            max_y_f = max_y_f.max(e.y1);
        }

        #[expect(clippy::cast_possible_truncation)]
        let mut y_start = (min_y_f - 0.5).ceil() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let mut y_end = (max_y_f - 0.5).ceil() as i32;
        if self.has_clip {
            y_start = y_start.max(self.clip_lo_y);
            y_end = y_end.min(self.clip_hi_y);
        }
        if y_start >= y_end {
            return;
        }
        // Guard against pathological unbounded shapes without a clip box.
        let max_rows = 65_536i32;
        if y_end.saturating_sub(y_start) > max_rows {
            y_end = y_start.saturating_add(max_rows);
        }

        // Sort edges by top y so each scanline only inspects currently active edges.
        self.edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
        let mut active: Vec<ActiveEdge> = Vec::with_capacity(self.edges.len().min(64));
        let mut edge_idx = 0usize;
        let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(16);
        let mut row_spans: Vec<(i32, i32)> = Vec::with_capacity(8);
        let mut box_min_x = i32::MAX;
        let mut box_min_y = i32::MAX;
        let mut box_max_x = i32::MIN;
        let mut box_max_y = i32::MIN;

        for y in y_start..y_end {
            #[expect(clippy::cast_precision_loss)]
            let sy = y as f32 + 0.5;
            while let Some(e) = self.edges.get(edge_idx) {
                if e.y0 > sy {
                    break;
                }
                if sy < e.y1 {
                    active.push(ActiveEdge {
                        x0: e.x0,
                        y0: e.y0,
                        y1: e.y1,
                        inv_slope: (e.x1 - e.x0) / (e.y1 - e.y0),
                        dir: e.dir,
                    });
                }
                edge_idx += 1;
            }
            active.retain(|e| sy < e.y1);
            if active.len() < 2 {
                continue;
            }
            crossings.clear();
            for e in &active {
                let x = (sy - e.y0).mul_add(e.inv_slope, e.x0);
                crossings.push((x, e.dir));
            }
            crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));

            row_spans.clear();
            if self.rule == WIND_EVEN_ODD {
                let mut i = 0usize;
                while i + 1 < crossings.len() {
                    let xa = crossings.get(i).map_or(0.0, |c| c.0);
                    let xb = crossings.get(i + 1).map_or(0.0, |c| c.0);
                    #[expect(clippy::cast_possible_truncation)]
                    let mut ix0 = (xa - 0.5).ceil() as i32;
                    #[expect(clippy::cast_possible_truncation)]
                    let mut ix1 = (xb - 0.5).ceil() as i32;
                    if self.has_clip {
                        ix0 = ix0.max(self.clip_lo_x);
                        ix1 = ix1.min(self.clip_hi_x);
                    }
                    if ix0 < ix1 {
                        coalesce_row_span(&mut row_spans, ix0, ix1);
                    }
                    i += 2;
                }
            } else {
                let mut winding = 0i32;
                let mut inside_start = 0.0f32;
                for &(x, dir) in &crossings {
                    let was_inside = winding != 0;
                    winding += dir;
                    let is_inside = winding != 0;
                    if !was_inside && is_inside {
                        inside_start = x;
                    } else if was_inside && !is_inside {
                        #[expect(clippy::cast_possible_truncation)]
                        let mut ix0 = (inside_start - 0.5).ceil() as i32;
                        #[expect(clippy::cast_possible_truncation)]
                        let mut ix1 = (x - 0.5).ceil() as i32;
                        if self.has_clip {
                            ix0 = ix0.max(self.clip_lo_x);
                            ix1 = ix1.min(self.clip_hi_x);
                        }
                        if ix0 < ix1 {
                            coalesce_row_span(&mut row_spans, ix0, ix1);
                        }
                    }
                }
            }

            for &(ix0, ix1) in &row_spans {
                box_min_x = box_min_x.min(ix0);
                box_max_x = box_max_x.max(ix1);
                box_min_y = box_min_y.min(y);
                box_max_y = box_max_y.max(y + 1);

                // Vertically coalesce single-span rows with identical horizontal bounds.
                if let Some(prev) = self.spans.last_mut()
                    && prev[0] == ix0
                    && prev[2] == ix1
                    && prev[3] == y
                {
                    prev[3] = y + 1;
                } else {
                    self.spans.push([ix0, y, ix1, y + 1]);
                }
            }
        }

        if !self.spans.is_empty() {
            self.bounds = [box_min_x, box_min_y, box_max_x, box_max_y];
        }
    }

    pub(crate) fn next_span(&mut self) -> Option<[i32; 4]> {
        self.ensure_built();
        let span = self.spans.get(self.cursor).copied()?;
        self.cursor += 1;
        Some(span)
    }

    pub(crate) fn skip_down_to(&mut self, y: i32) {
        self.ensure_built();
        while let Some(span) = self.spans.get_mut(self.cursor) {
            if span[3] <= y {
                self.cursor += 1;
            } else {
                if span[1] < y {
                    span[1] = y;
                }
                break;
            }
        }
    }
}

fn coalesce_row_span(spans: &mut Vec<(i32, i32)>, x0: i32, x1: i32) {
    if let Some(last) = spans.last_mut()
        && x0 <= last.1
    {
        last.1 = last.1.max(x1);
        return;
    }
    spans.push((x0, x1));
}

/// Adaptively flattens a quadratic Bezier curve into line segment endpoints.
#[expect(clippy::too_many_arguments)]
pub(crate) fn flatten_quad(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    depth: u8,
    out: &mut Vec<(f32, f32)>,
) {
    let dx = x2 - x0;
    let dy = y2 - y0;
    let mx = f32::midpoint(x0, x2) - x1;
    let my = f32::midpoint(y0, y2) - y1;
    let dist_sq = my.mul_add(my, mx * mx);
    let chord_sq = dy.mul_add(dy, dx * dx);
    if depth >= MAX_SUBDIV_DEPTH || (dist_sq <= FLATNESS_SQ && chord_sq < 16_384.0) {
        out.push((x2, y2));
        return;
    }
    let left_x = f32::midpoint(x0, x1);
    let left_y = f32::midpoint(y0, y1);
    let right_x = f32::midpoint(x1, x2);
    let right_y = f32::midpoint(y1, y2);
    let mid_x = f32::midpoint(left_x, right_x);
    let mid_y = f32::midpoint(left_y, right_y);
    flatten_quad(x0, y0, left_x, left_y, mid_x, mid_y, depth + 1, out);
    flatten_quad(mid_x, mid_y, right_x, right_y, x2, y2, depth + 1, out);
}

/// Adaptively flattens a cubic Bezier curve into line segment endpoints.
#[expect(clippy::too_many_arguments)]
pub(crate) fn flatten_cubic(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    x3: f32,
    y3: f32,
    depth: u8,
    out: &mut Vec<(f32, f32)>,
) {
    let ux = 2.0f32.mul_add(-x0, 3.0 * x1) - x3;
    let uy = 2.0f32.mul_add(-y0, 3.0 * y1) - y3;
    let vx = 2.0f32.mul_add(-x3, 3.0 * x2) - x0;
    let vy = 2.0f32.mul_add(-y3, 3.0 * y2) - y0;
    let max_err_sq = (ux * ux).max(vx * vx) + (uy * uy).max(vy * vy);
    if depth >= MAX_SUBDIV_DEPTH || max_err_sq <= 16.0 * FLATNESS_SQ {
        out.push((x3, y3));
        return;
    }
    let ab_x = f32::midpoint(x0, x1);
    let ab_y = f32::midpoint(y0, y1);
    let bc_x = f32::midpoint(x1, x2);
    let bc_y = f32::midpoint(y1, y2);
    let cd_x = f32::midpoint(x2, x3);
    let cd_y = f32::midpoint(y2, y3);
    let left_ctrl_x = f32::midpoint(ab_x, bc_x);
    let left_ctrl_y = f32::midpoint(ab_y, bc_y);
    let right_ctrl_x = f32::midpoint(bc_x, cd_x);
    let right_ctrl_y = f32::midpoint(bc_y, cd_y);
    let mid_x = f32::midpoint(left_ctrl_x, right_ctrl_x);
    let mid_y = f32::midpoint(left_ctrl_y, right_ctrl_y);
    flatten_cubic(
        x0,
        y0,
        ab_x,
        ab_y,
        left_ctrl_x,
        left_ctrl_y,
        mid_x,
        mid_y,
        depth + 1,
        out,
    );
    flatten_cubic(
        mid_x,
        mid_y,
        right_ctrl_x,
        right_ctrl_y,
        cd_x,
        cd_y,
        x3,
        y3,
        depth + 1,
        out,
    );
}

/// Feeds a `Path2D$Float` segment stream into `ShapeSpanIteratorState`.
pub(crate) fn feed_path2d_float(
    iter: &mut ShapeSpanIteratorState,
    point_types: &[i8],
    num_types: usize,
    coords: &[f32],
    trans_x: f32,
    trans_y: f32,
) {
    let mut ci = 0usize;
    for &raw_type in point_types.iter().take(num_types) {
        match i32::from(raw_type) {
            SEG_MOVETO => {
                if let (Some(&x), Some(&y)) = (coords.get(ci), coords.get(ci + 1)) {
                    iter.move_to(x + trans_x, y + trans_y);
                }
                ci += 2;
            }
            SEG_LINETO => {
                if let (Some(&x), Some(&y)) = (coords.get(ci), coords.get(ci + 1)) {
                    iter.line_to(x + trans_x, y + trans_y);
                }
                ci += 2;
            }
            SEG_QUADTO => {
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2)) = (
                    coords.get(ci),
                    coords.get(ci + 1),
                    coords.get(ci + 2),
                    coords.get(ci + 3),
                ) {
                    iter.quad_to(x1 + trans_x, y1 + trans_y, x2 + trans_x, y2 + trans_y);
                }
                ci += 4;
            }
            SEG_CUBICTO => {
                if let (Some(&x1), Some(&y1), Some(&x2), Some(&y2), Some(&x3), Some(&y3)) = (
                    coords.get(ci),
                    coords.get(ci + 1),
                    coords.get(ci + 2),
                    coords.get(ci + 3),
                    coords.get(ci + 4),
                    coords.get(ci + 5),
                ) {
                    iter.curve_to(
                        x1 + trans_x,
                        y1 + trans_y,
                        x2 + trans_x,
                        y2 + trans_y,
                        x3 + trans_x,
                        y3 + trans_y,
                    );
                }
                ci += 6;
            }
            SEG_CLOSE => {
                iter.close_path();
            }
            _ => {}
        }
    }
    iter.path_done();
}

/// Standard integer Bresenham line algorithm.
///
/// When `include_last` is `true`, both endpoints `(x0, y0)` and `(x1, y1)` are visited.
/// When `include_last` is `false`, the final pixel `(x1, y1)` is skipped (preventing double-draws
/// at shared polyline/polygon vertices under alpha blending or XOR).
pub(crate) fn bresenham_line(
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    include_last: bool,
    mut plot: impl FnMut(i32, i32),
) {
    let mut x = x0;
    let mut y = y0;
    let dx = i64::from(x1) - i64::from(x0);
    let dy = i64::from(y1) - i64::from(y0);
    let sx = if dx >= 0 { 1 } else { -1 };
    let sy = if dy >= 0 { 1 } else { -1 };
    let adx = dx.abs();
    let ady = dy.abs();

    if adx == 0 && ady == 0 {
        if include_last {
            plot(x, y);
        }
        return;
    }

    let mut err = adx - ady;
    loop {
        if x == x1 && y == y1 {
            if include_last {
                plot(x, y);
            }
            break;
        }
        plot(x, y);
        let e2 = err * 2;
        // Java2D advances the minor axis when the midpoint falls exactly on a tie.
        if e2 >= -ady {
            err -= ady;
            x += sx;
        }
        if e2 <= adx {
            err += adx;
            y += sy;
        }
    }
}

/// Tests whether point `(px, py)` lies inside parallelogram `(x0, y0) + u*(dx1, dy1) + v*(dx2, dy2)`
/// for `u ∈ [0, 1]` and `v ∈ [0, 1]`.
#[inline]
#[must_use]
#[expect(clippy::too_many_arguments)]
pub(crate) fn point_in_parallelogram(
    px: f64,
    py: f64,
    x0: f64,
    y0: f64,
    dx1: f64,
    dy1: f64,
    dx2: f64,
    dy2: f64,
) -> bool {
    let det = dy1.mul_add(-dx2, dx1 * dy2);
    if det.abs() < 1e-12 {
        return false;
    }
    let rx = px - x0;
    let ry = py - y0;
    let u = ry.mul_add(-dx2, rx * dy2) / det;
    let v = dy1.mul_add(-rx, dx1 * ry) / det;
    (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)
}

/// Offset each side of a parallelogram by half the signed pen width along that axis.
/// Positive widths describe the outside of a centered stroke and negative widths its hole.
pub(crate) fn offset_parallelogram(
    [x, y, dx1, dy1, dx2, dy2]: [f64; 6],
    width1: f64,
    width2: f64,
) -> [f64; 6] {
    let half_x = dx1.mul_add(width1, dx2 * width2) * 0.5;
    let half_y = dy1.mul_add(width1, dy2 * width2) * 0.5;
    [
        x - half_x,
        y - half_y,
        dx1 * (1.0 + width1),
        dy1 * (1.0 + width1),
        dx2 * (1.0 + width2),
        dy2 * (1.0 + width2),
    ]
}

/// Computes anti-aliased pixel coverage `0..=255` for pixel `(px, py)` (covering `[px, px+1] x
/// [py, py+1]`) against a parallelogram.
#[must_use]
#[expect(clippy::too_many_arguments)]
pub(crate) fn parallelogram_aa_coverage(
    px: i32,
    py: i32,
    x0: f64,
    y0: f64,
    dx1: f64,
    dy1: f64,
    dx2: f64,
    dy2: f64,
) -> u8 {
    let fpx = f64::from(px);
    let fpy = f64::from(py);

    // Exact analytic fast path for axis-aligned rectangles.
    if dy1.abs() < 1e-9 && dx2.abs() < 1e-9 {
        let rx0 = x0.min(x0 + dx1);
        let rx1 = x0.max(x0 + dx1);
        let ry0 = y0.min(y0 + dy2);
        let ry1 = y0.max(y0 + dy2);
        let ox = (rx1.min(fpx + 1.0) - rx0.max(fpx)).clamp(0.0, 1.0);
        let oy = (ry1.min(fpy + 1.0) - ry0.max(fpy)).clamp(0.0, 1.0);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return (ox * oy).mul_add(255.0, 0.5).clamp(0.0, 255.0) as u8;
    }
    if dx1.abs() < 1e-9 && dy2.abs() < 1e-9 {
        let rx0 = x0.min(x0 + dx2);
        let rx1 = x0.max(x0 + dx2);
        let ry0 = y0.min(y0 + dy1);
        let ry1 = y0.max(y0 + dy1);
        let ox = (rx1.min(fpx + 1.0) - rx0.max(fpx)).clamp(0.0, 1.0);
        let oy = (ry1.min(fpy + 1.0) - ry0.max(fpy)).clamp(0.0, 1.0);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return (ox * oy).mul_add(255.0, 0.5).clamp(0.0, 255.0) as u8;
    }

    // 4x4 stratified subpixel sampling for general sheared/rotated parallelograms.
    let offsets = [0.125, 0.375, 0.625, 0.875];
    let mut hits = 0u32;
    for &oy in &offsets {
        for &ox in &offsets {
            if point_in_parallelogram(fpx + ox, fpy + oy, x0, y0, dx1, dy1, dx2, dy2) {
                hits += 1;
            }
        }
    }
    u8::try_from((hits * 255 + 8) / 16).unwrap_or(255)
}

/// Computes pixel bounding box `[min_x, min_y, max_x, max_y]` (exclusive upper) for a parallelogram.
#[must_use]
pub(crate) fn parallelogram_bounds(
    x0: f64,
    y0: f64,
    dx1: f64,
    dy1: f64,
    dx2: f64,
    dy2: f64,
) -> [i32; 4] {
    let xs = [x0, x0 + dx1, x0 + dx2, x0 + dx1 + dx2];
    let ys = [y0, y0 + dy1, y0 + dy2, y0 + dy1 + dy2];
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let max_y = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return [0, 0, 0, 0];
    }
    #[expect(clippy::cast_possible_truncation)]
    [
        min_x.floor() as i32,
        min_y.floor() as i32,
        max_x.ceil() as i32,
        max_y.ceil() as i32,
    ]
}

/// Snapshot ARGB buffer for deadlock-free, overlap-safe image blitting and resampling.
#[derive(Clone, Debug)]
pub(crate) struct ArgbBuffer {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl ArgbBuffer {
    #[inline]
    #[must_use]
    pub(crate) fn get(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 {
            return 0;
        }
        let ux = usize::try_from(x).unwrap_or(usize::MAX);
        let uy = usize::try_from(y).unwrap_or(usize::MAX);
        if ux >= self.width || uy >= self.height {
            return 0;
        }
        self.pixels.get(uy * self.width + ux).copied().unwrap_or(0)
    }

    #[inline]
    #[must_use]
    pub(crate) fn get_clamped(&self, x: i32, y: i32) -> u32 {
        if self.width == 0 || self.height == 0 {
            return 0;
        }
        let max_x = i32::try_from(self.width - 1).unwrap_or(0);
        let max_y = i32::try_from(self.height - 1).unwrap_or(0);
        self.get(x.clamp(0, max_x), y.clamp(0, max_y))
    }

    /// Samples the buffer at continuous coordinates `(sx, sy)` using nearest, bilinear, or bicubic
    /// interpolation in premultiplied space, returning straight `0xAARRGGBB`.
    #[must_use]
    pub(crate) fn sample(&self, sx: f64, sy: f64, interp_type: i32) -> u32 {
        match interp_type {
            INTERP_BILINEAR => self.sample_bilinear(sx, sy),
            INTERP_BICUBIC => self.sample_bicubic(sx, sy),
            _ => {
                #[expect(clippy::cast_possible_truncation)]
                let ix = sx.floor() as i32;
                #[expect(clippy::cast_possible_truncation)]
                let iy = sy.floor() as i32;
                self.get_clamped(ix, iy)
            }
        }
    }

    fn sample_bilinear(&self, sx: f64, sy: f64) -> u32 {
        let pos_x = sx - 0.5;
        let pos_y = sy - 0.5;
        #[expect(clippy::cast_possible_truncation)]
        let x0 = pos_x.floor() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let y0 = pos_y.floor() as i32;
        let wx = pos_x - f64::from(x0);
        let wy = pos_y - f64::from(y0);

        let p00 = argb_to_premul_f64(self.get_clamped(x0, y0));
        let p10 = argb_to_premul_f64(self.get_clamped(x0 + 1, y0));
        let p01 = argb_to_premul_f64(self.get_clamped(x0, y0 + 1));
        let p11 = argb_to_premul_f64(self.get_clamped(x0 + 1, y0 + 1));

        let bilerp = |c00: f64, c10: f64, c01: f64, c11: f64| -> f64 {
            let top = (c10 - c00).mul_add(wx, c00);
            let bot = (c11 - c01).mul_add(wx, c01);
            (bot - top).mul_add(wy, top)
        };
        let out = [
            bilerp(p00[0], p10[0], p01[0], p11[0]),
            bilerp(p00[1], p10[1], p01[1], p11[1]),
            bilerp(p00[2], p10[2], p01[2], p11[2]),
            bilerp(p00[3], p10[3], p01[3], p11[3]),
        ];
        premul_f64_to_argb(out)
    }

    fn sample_bicubic(&self, sx: f64, sy: f64) -> u32 {
        let pos_x = sx - 0.5;
        let pos_y = sy - 0.5;
        #[expect(clippy::cast_possible_truncation)]
        let x0 = pos_x.floor() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let y0 = pos_y.floor() as i32;
        let tx = pos_x - f64::from(x0);
        let ty = pos_y - f64::from(y0);

        let wx = [
            cubic_weight(1.0 + tx),
            cubic_weight(tx),
            cubic_weight(1.0 - tx),
            cubic_weight(2.0 - tx),
        ];
        let wy = [
            cubic_weight(1.0 + ty),
            cubic_weight(ty),
            cubic_weight(1.0 - ty),
            cubic_weight(2.0 - ty),
        ];

        let mut acc = [0.0f64; 4];
        for (j, &w_y) in wy.iter().enumerate() {
            let sample_y = y0 + i32::try_from(j).unwrap_or(0) - 1;
            let mut row = [0.0f64; 4];
            for (i, &w_x) in wx.iter().enumerate() {
                let sample_x = x0 + i32::try_from(i).unwrap_or(0) - 1;
                let p = argb_to_premul_f64(self.get_clamped(sample_x, sample_y));
                for (slot, &ch) in row.iter_mut().zip(&p) {
                    *slot = ch.mul_add(w_x, *slot);
                }
            }
            for (slot, &ch) in acc.iter_mut().zip(&row) {
                *slot = f64::mul_add(ch, w_y, *slot);
            }
        }
        premul_f64_to_argb(acc)
    }
}

#[inline]
fn cubic_weight(d: f64) -> f64 {
    // Catmull-Rom / Keys cubic kernel (a = -0.5)
    let x = d.abs();
    if x < 1.0 {
        (1.5f64.mul_add(x, -2.5) * x).mul_add(x, 1.0)
    } else if x < 2.0 {
        (-0.5f64).mul_add(x, 2.5).mul_add(x, -4.0).mul_add(x, 2.0)
    } else {
        0.0
    }
}

#[inline]
fn argb_to_premul_f64(argb: u32) -> [f64; 4] {
    let a = f64::from((argb >> 24) & 0xFF) / 255.0;
    let r = f64::from((argb >> 16) & 0xFF) / 255.0 * a;
    let g = f64::from((argb >> 8) & 0xFF) / 255.0 * a;
    let b = f64::from(argb & 0xFF) / 255.0 * a;
    [a, r, g, b]
}

#[inline]
fn premul_f64_to_argb(pre: [f64; 4]) -> u32 {
    let a = pre[0].clamp(0.0, 1.0);
    if a <= 1e-6 {
        return 0;
    }
    let inv_a = 1.0 / a;
    let r = (pre[1] * inv_a).clamp(0.0, 1.0);
    let g = (pre[2] * inv_a).clamp(0.0, 1.0);
    let b = (pre[3] * inv_a).clamp(0.0, 1.0);
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ia = a.mul_add(255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ir = r.mul_add(255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ig = g.mul_add(255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ib = b.mul_add(255.0, 0.5) as u32;
    (ia << 24) | (ir << 16) | (ig << 8) | ib
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_paths_apply_winding_clip_and_skip() {
        let segments = [0, 1, 1, 1, 4, 0, 1, 1, 1, 4];
        let coords = [
            0., 0., 6., 0., 6., 6., 0., 6., 2., 2., 4., 2., 4., 4., 2., 4.,
        ];
        for rule in [WIND_EVEN_ODD, WIND_NON_ZERO] {
            let mut state = ShapeSpanIteratorState {
                rule,
                ..Default::default()
            };
            state.intersect_clip_box(10, 0, 16, 6);
            state.intersect_clip_box(11, 1, 15, 5);
            feed_path2d_float(&mut state, &segments, segments.len(), &coords, 10., 0.);
            assert_eq!(state.bounds, [11, 1, 15, 5]);
            state.skip_down_to(2);
            assert_eq!(
                state.next_span(),
                Some(if rule == WIND_EVEN_ODD {
                    [11, 2, 12, 3]
                } else {
                    [11, 2, 15, 5]
                })
            );
            if rule == WIND_EVEN_ODD {
                assert_eq!(state.next_span(), Some([14, 2, 15, 3]));
            }
            state.skip_down_to(5);
            assert_eq!(state.next_span(), None);
        }
    }

    #[test]
    fn span_boundaries_include_the_first_pixel_center() {
        let segments = [0, 1, 1, 1, 4];
        for (normalize, left, top) in [(true, -1.0, 2.0), (false, -0.5, 2.5)] {
            let mut state = ShapeSpanIteratorState {
                normalize,
                ..Default::default()
            };
            let right = left + 3.0;
            let bottom = top + 2.0;
            let coords = [left, top, right, top, right, bottom, left, bottom];
            feed_path2d_float(&mut state, &segments, segments.len(), &coords, 0., 0.);
            assert_eq!(state.next_span(), Some([-1, 2, 2, 4]));
            assert_eq!(state.next_span(), None);
        }
    }

    #[test]
    fn curved_segment_streams_translate_and_close() {
        let coords = [0., 4., 0., 0., 4., 0., 8., 0., 8., 4., 4., 4.];
        let mut state = ShapeSpanIteratorState::default();
        feed_path2d_float(&mut state, &[0, 2, 3, 4], 4, &coords, 2., 3.);
        let bounds = state.bounds;
        assert!(bounds[0] >= 2 && bounds[1] == 3 && bounds[2] <= 10 && bounds[3] == 7);
        assert!(
            state
                .spans
                .iter()
                .any(|s| s[0] <= 5 && s[2] > 5 && s[1] == 5)
        );
        state.set_clip_box(3, 4, 3, 6);
        assert!(state.next_span().is_none());
    }

    #[test]
    fn reversed_and_sheared_parallelograms_preserve_pixel_coverage() {
        assert_eq!(
            parallelogram_bounds(2.25, 1.5, -2., 0., 0., 1.),
            [0, 1, 3, 3]
        );
        assert_eq!(
            parallelogram_aa_coverage(0, 1, 2.25, 1.5, -2., 0., 0., 1.),
            96
        );
        assert_eq!(
            parallelogram_aa_coverage(0, 1, 2.25, 1.5, 0., 1., -2., 0.),
            96
        );
        let coverage = parallelogram_aa_coverage(1, 0, 0., 0., 1., 0., 1., 1.);
        assert!(coverage > 0 && coverage < 255);
        assert_eq!(
            coverage,
            parallelogram_aa_coverage(1, 0, 2., 1., -1., 0., -1., -1.)
        );
        assert!(!point_in_parallelogram(0., 0., 0., 0., 1., 1., 2., 2.));
    }

    #[test]
    fn filters_interpolate_premultiplied_colors_and_clamp_edges() {
        let image = ArgbBuffer {
            width: 2,
            height: 1,
            pixels: vec![0x00ff_0000, 0xff00_00ff],
        };
        for filter in [INTERP_BILINEAR, INTERP_BICUBIC] {
            assert_eq!(image.sample(1., 0.5, filter), 0x8000_00ff);
            assert_eq!(image.sample(-3., 0.5, filter), 0);
            assert_eq!(image.sample(4., 0.5, filter), 0xff00_00ff);
        }
        assert_eq!(image.sample(1., 0.5, INTERP_NEAREST), 0xff00_00ff);
        assert_eq!(image.get(2, 0), 0);
    }
}
