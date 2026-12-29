//! Glyph metrics, vector outline extraction, and bitmap/subpixel rasterization via `swash`.

#![forbid(unsafe_code)]

use super::face::FontFace;
use super::{
    AA_LCD_HBGR, AA_LCD_HRGB, AA_LCD_VBGR, AA_LCD_VRGB, AA_OFF, FM_OFF, INVISIBLE_GLYPH_THRESHOLD,
};
use crate::sun::font::strikecache;
use ristretto_types::{Result, VM};
use std::cell::RefCell;
use std::sync::Arc;
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Command, Format, PathData, Transform, Vector};

thread_local! {
    /// Per-thread reusable `swash::ScaleContext` avoiding heap reallocations per glyph.
    static SCALE_CONTEXT: RefCell<ScaleContext> = RefCell::new(ScaleContext::new());
}

/// `Path2D` segment type constants.
const SEG_MOVETO: i8 = 0;
const SEG_LINETO: i8 = 1;
const SEG_QUADTO: i8 = 2;
const SEG_CUBICTO: i8 = 3;
const SEG_CLOSE: i8 = 4;

/// Metrics returned for `sun.font.StrikeMetrics`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StrikeMetricsData {
    pub ascent_x: f32,
    pub ascent_y: f32,
    pub descent_x: f32,
    pub descent_y: f32,
    pub baseline_x: f32,
    pub baseline_y: f32,
    pub leading_x: f32,
    pub leading_y: f32,
    pub max_advance_x: f32,
    pub max_advance_y: f32,
}

/// Rasterized glyph ready to be written into `StrikeCache` off-heap `GlyphInfo` memory.
#[derive(Clone, Debug)]
pub(crate) struct RasterizedGlyph {
    pub advance_x: f32,
    pub advance_y: f32,
    pub width: u16,
    pub height: u16,
    pub row_bytes: u16,
    pub top_left_x: f32,
    pub top_left_y: f32,
    pub pixels: Vec<u8>,
}

/// Per-strike scaler context holding transform, AA/FM hints, and synthetic style factors.
#[derive(Clone, Debug)]
pub(crate) struct ScalerContext {
    pub face: Arc<FontFace>,
    /// 2x2 device-space glyph transform `[m00, m10, m01, m11]` (`Java2D` Y-down).
    pub glyph_tx: [f64; 4],
    /// Inverse device transform `[m00, m10, m01, m11]` (identity for `FreetypeFontScaler`).
    pub inv_dev_tx: [f64; 4],
    pub aa_hint: i32,
    pub fm_hint: i32,
    pub boldness: f32,
    pub italic: f32,
}

/// Multiplies two 2x2 matrices `a * b` stored in `AffineTransform` column order
/// `[m00, m10, m01, m11]`.
#[must_use]
pub(crate) fn multiply_2x2(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[2].mul_add(b[1], a[0] * b[0]),
        a[3].mul_add(b[1], a[1] * b[0]),
        a[2].mul_add(b[3], a[0] * b[2]),
        a[3].mul_add(b[3], a[1] * b[2]),
    ]
}

impl ScalerContext {
    /// Returns the effective point/pixel scale height derived from `glyph_tx`.
    #[must_use]
    pub(crate) fn point_size(&self) -> f64 {
        if !self.glyph_tx.iter().all(|v| v.is_finite()) {
            return f64::NAN;
        }
        let sy = self.glyph_tx[2].hypot(self.glyph_tx[3]);
        if sy > 1e-6 {
            sy
        } else {
            self.glyph_tx[0].hypot(self.glyph_tx[1]).max(1.0)
        }
    }

    /// Returns user-space transform `inv_dev_tx * glyph_tx` (used by `CStrike.getNativeGlyphAdvance`).
    #[must_use]
    pub(crate) fn user_tx(&self) -> [f64; 4] {
        multiply_2x2(self.inv_dev_tx, self.glyph_tx)
    }

    /// Returns `glyph_tx` concatenated with synthetic italic shear when `self.italic != 0.0`.
    #[must_use]
    fn effective_glyph_tx(&self) -> [f64; 4] {
        if self.italic.abs() > 1e-6 {
            let shear = -f64::from(self.italic) * 0.3;
            multiply_2x2(self.glyph_tx, [1.0, 0.0, shear, 1.0])
        } else {
            self.glyph_tx
        }
    }

    /// Returns true when `tx` is upright (no rotation/skew).
    #[must_use]
    fn is_upright(tx: [f64; 4]) -> bool {
        tx[1].abs() < 1e-5 && tx[2].abs() < 1e-5
    }

    /// Returns the normalized Y-up `zeno::Transform` to apply after `swash` scales by `point_size()`.
    #[must_use]
    fn normalized_zeno_transform(&self, pt_size: f64) -> Option<Transform> {
        let eff = self.effective_glyph_tx();
        let inv_pt = 1.0 / pt_size.max(1e-6);
        #[expect(clippy::cast_possible_truncation)]
        let xx = (eff[0] * inv_pt) as f32;
        #[expect(clippy::cast_possible_truncation)]
        let xy = (-eff[1] * inv_pt) as f32;
        #[expect(clippy::cast_possible_truncation)]
        let yx = (-eff[2] * inv_pt) as f32;
        #[expect(clippy::cast_possible_truncation)]
        let yy = (eff[3] * inv_pt) as f32;
        if (xx - 1.0).abs() < 1e-4 && xy.abs() < 1e-4 && yx.abs() < 1e-4 && (yy - 1.0).abs() < 1e-4
        {
            None
        } else {
            Some(Transform::new(xx, xy, yx, yy, 0.0, 0.0))
        }
    }

    /// Computes embolden strength in pixels when synthetic bold is enabled.
    #[must_use]
    fn embolden_strength(&self, pt_size: f64) -> f32 {
        if self.boldness > 1.01 {
            #[expect(clippy::cast_possible_truncation)]
            let s = ((f64::from(self.boldness) - 1.0) * pt_size * 0.05) as f32;
            s.clamp(0.35, 4.0)
        } else {
            0.0
        }
    }

    /// Resolves a `CStrike` glyph code (where negative values encode `-codepoint`).
    #[must_use]
    pub(crate) fn resolve_glyph_id(&self, glyph_code: i32) -> Option<u16> {
        if glyph_code >= INVISIBLE_GLYPH_THRESHOLD {
            return None;
        }
        if glyph_code < 0 {
            let cp = glyph_code.unsigned_abs();
            Some(self.face.map_char(cp))
        } else {
            u16::try_from(glyph_code).ok()
        }
    }

    /// Computes strike font metrics. When `unit_em_only` is `true` (for `CStrike.getFontMetrics`),
    /// returns 1.0-EM normalized metrics because `CStrike.java` multiplies by `glyphTx` and `invDevTx`.
    #[must_use]
    pub(crate) fn compute_strike_metrics(&self, unit_em_only: bool) -> StrikeMetricsData {
        let upem = f64::from(self.face.units_per_em).max(1.0);
        let a = f64::from(self.face.ascent_units) / upem;
        let d = f64::from(self.face.descent_units) / upem;
        let l = f64::from(self.face.leading_units) / upem;
        let m = f64::from(self.face.max_advance_units) / upem;

        if unit_em_only {
            #[expect(clippy::cast_possible_truncation)]
            return StrikeMetricsData {
                ascent_x: 0.0,
                ascent_y: -a as f32,
                descent_x: 0.0,
                descent_y: d as f32,
                baseline_x: 0.0,
                baseline_y: 0.0,
                leading_x: 0.0,
                leading_y: l as f32,
                max_advance_x: m as f32,
                max_advance_y: 0.0,
            };
        }

        let tx = self.glyph_tx;
        let xform = |vx: f64, vy: f64| -> (f64, f64) {
            (tx[2].mul_add(vy, tx[0] * vx), tx[3].mul_add(vy, tx[1] * vx))
        };
        let (mut ax, mut ay) = xform(0.0, -a);
        let (mut dx, mut dy) = xform(0.0, d);
        let (mut lx, mut ly) = xform(0.0, l);
        let (mut mx, mut my) = xform(m, 0.0);

        if self.fm_hint == FM_OFF && Self::is_upright(tx) {
            ax = ax.round();
            ay = ay.round();
            dx = dx.round();
            dy = dy.round();
            lx = lx.round();
            ly = ly.round();
            mx = mx.round();
            my = my.round();
        }

        #[expect(clippy::cast_possible_truncation)]
        StrikeMetricsData {
            ascent_x: ax as f32,
            ascent_y: ay as f32,
            descent_x: dx as f32,
            descent_y: dy as f32,
            baseline_x: 0.0,
            baseline_y: 0.0,
            leading_x: lx as f32,
            leading_y: ly as f32,
            max_advance_x: mx as f32,
            max_advance_y: my as f32,
        }
    }

    /// Computes horizontal & vertical advance `(adv_x, adv_y)` for `glyph_id`.
    #[must_use]
    pub(crate) fn glyph_advance(&self, glyph_id: u16, use_user_tx: bool) -> (f32, f32) {
        let Some(font_ref) = self.face.as_font_ref() else {
            return (0.0, 0.0);
        };
        let upem = f64::from(self.face.units_per_em).max(1.0);
        let raw_adv = f64::from(font_ref.glyph_metrics(&[]).advance_width(glyph_id));
        let adv_em = raw_adv / upem;
        let tx = if use_user_tx {
            self.user_tx()
        } else {
            self.glyph_tx
        };
        let mut ax = tx[0] * adv_em;
        let mut ay = tx[1] * adv_em;
        if self.boldness > 1.01 && raw_adv > 0.0 {
            let bump = f64::from(self.embolden_strength(self.point_size()));
            let scale_len = tx[0].hypot(tx[1]);
            if scale_len > 1e-6 {
                ax = f64::mul_add(bump, tx[0] / scale_len, ax);
                ay = f64::mul_add(bump, tx[1] / scale_len, ay);
            }
        }
        if self.fm_hint == FM_OFF && Self::is_upright(tx) {
            ax = ax.round();
            ay = ay.round();
        }
        #[expect(clippy::cast_possible_truncation)]
        (ax as f32, ay as f32)
    }

    /// Extracts a transformed `Java2D` Y-down vector outline for `glyph_id` translated by
    /// `(offset_x, offset_y)`.
    #[must_use]
    pub(crate) fn glyph_outline(
        &self,
        glyph_id: u16,
        offset_x: f32,
        offset_y: f32,
    ) -> (Vec<i8>, Vec<f32>) {
        let Some(font_ref) = self.face.as_font_ref() else {
            return (Vec::new(), Vec::new());
        };
        let pt_size = self.point_size();
        SCALE_CONTEXT.with(|cell| {
            let mut scale_ctx = cell.borrow_mut();
            #[expect(clippy::cast_possible_truncation)]
            let mut scaler = scale_ctx
                .builder(font_ref)
                .size(pt_size as f32)
                .hint(false)
                .build();
            let Some(mut outline) = scaler.scale_outline(glyph_id) else {
                return (Vec::new(), Vec::new());
            };
            let embolden = self.embolden_strength(pt_size);
            if embolden > 0.0 {
                outline.embolden(embolden, embolden);
            }
            if let Some(tx) = self.normalized_zeno_transform(pt_size) {
                outline.transform(&tx);
            }

            let mut types = Vec::new();
            let mut coords = Vec::new();
            for cmd in outline.path().commands() {
                match cmd {
                    Command::MoveTo(p) => {
                        types.push(SEG_MOVETO);
                        coords.push(p.x + offset_x);
                        coords.push(-p.y + offset_y);
                    }
                    Command::LineTo(p) => {
                        types.push(SEG_LINETO);
                        coords.push(p.x + offset_x);
                        coords.push(-p.y + offset_y);
                    }
                    Command::QuadTo(c, p) => {
                        types.push(SEG_QUADTO);
                        coords.push(c.x + offset_x);
                        coords.push(-c.y + offset_y);
                        coords.push(p.x + offset_x);
                        coords.push(-p.y + offset_y);
                    }
                    Command::CurveTo(c1, c2, p) => {
                        types.push(SEG_CUBICTO);
                        coords.push(c1.x + offset_x);
                        coords.push(-c1.y + offset_y);
                        coords.push(c2.x + offset_x);
                        coords.push(-c2.y + offset_y);
                        coords.push(p.x + offset_x);
                        coords.push(-p.y + offset_y);
                    }
                    Command::Close => {
                        types.push(SEG_CLOSE);
                    }
                }
            }
            (types, coords)
        })
    }

    /// Returns the `Java2D` Y-down bounding box `[x, y, width, height]` of `glyph_id`'s outline.
    #[must_use]
    pub(crate) fn glyph_outline_bounds(&self, glyph_id: u16) -> [f32; 4] {
        let Some(font_ref) = self.face.as_font_ref() else {
            return [0.0; 4];
        };
        let pt_size = self.point_size();
        SCALE_CONTEXT.with(|cell| {
            let mut scale_ctx = cell.borrow_mut();
            #[expect(clippy::cast_possible_truncation)]
            let mut scaler = scale_ctx
                .builder(font_ref)
                .size(pt_size as f32)
                .hint(false)
                .build();
            let Some(mut outline) = scaler.scale_outline(glyph_id) else {
                return [0.0; 4];
            };
            let embolden = self.embolden_strength(pt_size);
            if embolden > 0.0 {
                outline.embolden(embolden, embolden);
            }
            if let Some(tx) = self.normalized_zeno_transform(pt_size) {
                outline.transform(&tx);
            }
            if outline.points().is_empty() {
                return [0.0; 4];
            }
            let bounds = outline.bounds();
            let w = (bounds.max.x - bounds.min.x).max(0.0);
            let h = (bounds.max.y - bounds.min.y).max(0.0);
            // Convert Y-up bounds [min.y..max.y] to Java2D Y-down [-max.y..-min.y]
            [bounds.min.x, -bounds.max.y, w, h]
        })
    }

    /// Returns a specific scaled outline control point for `GPOS` anchor attachment.
    #[must_use]
    pub(crate) fn glyph_contour_point(
        &self,
        glyph_id: u16,
        pt_number: usize,
    ) -> Option<(f32, f32)> {
        let font_ref = self.face.as_font_ref()?;
        let pt_size = self.point_size();
        SCALE_CONTEXT.with(|cell| {
            let mut scale_ctx = cell.borrow_mut();
            #[expect(clippy::cast_possible_truncation)]
            let mut scaler = scale_ctx
                .builder(font_ref)
                .size(pt_size as f32)
                .hint(false)
                .build();
            let mut outline = scaler.scale_outline(glyph_id)?;
            let embolden = self.embolden_strength(pt_size);
            if embolden > 0.0 {
                outline.embolden(embolden, embolden);
            }
            if let Some(tx) = self.normalized_zeno_transform(pt_size) {
                outline.transform(&tx);
            }
            let pt = outline.points().get(pt_number)?;
            Some((pt.x, -pt.y))
        })
    }

    /// Rasterizes `glyph_id` into a `RasterizedGlyph` suitable for `StrikeCache` off-heap storage.
    #[expect(clippy::too_many_lines)]
    #[must_use]
    pub(crate) fn rasterize_glyph(
        &self,
        glyph_id: u16,
        subpixel_offset: (f32, f32),
    ) -> RasterizedGlyph {
        let (advance_x, advance_y) = self.glyph_advance(glyph_id, false);
        let empty = RasterizedGlyph {
            advance_x,
            advance_y,
            width: 0,
            height: 0,
            row_bytes: 0,
            top_left_x: 0.0,
            top_left_y: 0.0,
            pixels: Vec::new(),
        };
        let Some(font_ref) = self.face.as_font_ref() else {
            return empty;
        };
        let pt_size = self.point_size();
        if !pt_size.is_finite() || pt_size <= 0.0 {
            return empty;
        }
        let is_lcd = matches!(
            self.aa_hint,
            AA_LCD_HRGB | AA_LCD_HBGR | AA_LCD_VRGB | AA_LCD_VBGR
        );

        let hint = self.fm_hint == FM_OFF && Self::is_upright(self.glyph_tx);
        let embolden = self.embolden_strength(pt_size);
        let norm_tx = self.normalized_zeno_transform(pt_size);

        SCALE_CONTEXT.with(|cell| {
            let mut scale_ctx = cell.borrow_mut();
            #[expect(clippy::cast_possible_truncation)]
            let mut scaler = scale_ctx
                .builder(font_ref)
                .size(pt_size as f32)
                .hint(hint)
                .build();

            // For monochrome (AA_OFF) text, rasterize the hinted outline directly with
            // pixel-center non-zero winding + dropout control (matching FreeType
            // FT_RENDER_MODE_MONO) so 12pt stems stay crisp 1px instead of blotchy 2px
            // blobs or vanished thin crossbars.
            if self.aa_hint == AA_OFF
                && let Some(mut outline) = scaler.scale_outline(glyph_id)
            {
                if embolden > 0.0 {
                    outline.embolden(embolden, embolden);
                }
                if let Some(tx) = norm_tx {
                    outline.transform(&tx);
                }
                if let Some(mono) =
                    rasterize_mono_outline(&outline, subpixel_offset, advance_x, advance_y)
                {
                    return mono;
                }
            }

            // For subpixel LCD modes, rasterize hinted outline glyphs at 3x horizontal
            // resolution with Format::Alpha and apply FreeType's exact 5-tap FIR filter
            // ([8, 77, 86, 77, 8] / 256). Color emoji/bitmaps bypass 3x LCD stretching.
            let has_color_source = font_ref.color_palettes().next().is_some();
            if is_lcd && !has_color_source {
                let lcd_tx = match norm_tx {
                    Some(t) => Transform::new(t.xx * 3.0, t.xy, t.yx * 3.0, t.yy, 0.0, 0.0),
                    None => Transform::scale(3.0, 1.0),
                };
                let lcd_sources = [Source::Outline, Source::Bitmap(StrikeWith::BestFit)];
                let mut renderer = Render::new(&lcd_sources);
                renderer.format(Format::Alpha);
                renderer.offset(Vector::new(subpixel_offset.0 * 3.0, -subpixel_offset.1));
                if embolden > 0.0 {
                    renderer.embolden(embolden);
                }
                renderer.transform(Some(lcd_tx));
                if let Some(image) = renderer.render(&mut scaler, glyph_id)
                    && image.placement.width > 0
                    && image.placement.height > 0
                    && !image.data.is_empty()
                    && let Ok(height) = u16::try_from(image.placement.height)
                    && let Some((px_left, out_w, out_rb, pixels)) = filter_lcd_3x_alpha(
                        &image.data,
                        image.placement.left,
                        image.placement.width,
                        height,
                    )
                {
                    #[expect(clippy::cast_precision_loss)]
                    let top_left_x = px_left as f32;
                    #[expect(clippy::cast_precision_loss)]
                    let top_left_y = -(image.placement.top as f32);
                    return RasterizedGlyph {
                        advance_x,
                        advance_y,
                        width: out_w,
                        height,
                        row_bytes: out_rb,
                        top_left_x,
                        top_left_y,
                        pixels,
                    };
                }
            }

            let sources = [
                Source::ColorOutline(0),
                Source::ColorBitmap(StrikeWith::BestFit),
                Source::Outline,
                Source::Bitmap(StrikeWith::BestFit),
            ];
            let mut renderer = Render::new(&sources);
            renderer.format(Format::Alpha);
            renderer.offset(Vector::new(subpixel_offset.0, -subpixel_offset.1));
            if embolden > 0.0 {
                renderer.embolden(embolden);
            }
            if let Some(tx) = norm_tx {
                renderer.transform(Some(tx));
            }
            let Some(image) = renderer.render(&mut scaler, glyph_id) else {
                return empty;
            };
            let img_width = image.placement.width;
            let img_height = image.placement.height;
            if img_width == 0 || img_height == 0 || image.data.is_empty() {
                return empty;
            }
            let (Ok(width), Ok(height)) = (u16::try_from(img_width), u16::try_from(img_height))
            else {
                return empty;
            };

            #[expect(clippy::cast_precision_loss)]
            let top_left_x = image.placement.left as f32;
            #[expect(clippy::cast_precision_loss)]
            let top_left_y = -(image.placement.top as f32);

            let (row_bytes, pixels) = match image.content {
                Content::Color => {
                    // Convert straight RGBA bytes to premultiplied IntArgbPre (native-endian u32).
                    let Some(rb) = width.checked_mul(4) else {
                        return empty;
                    };
                    let mut out = Vec::with_capacity(usize::from(rb) * usize::from(height));
                    for chunk in image.data.as_chunks::<4>().0 {
                        let r = u32::from(chunk.first().copied().unwrap_or(0));
                        let g = u32::from(chunk.get(1).copied().unwrap_or(0));
                        let b = u32::from(chunk.get(2).copied().unwrap_or(0));
                        let a = u32::from(chunk.get(3).copied().unwrap_or(0));
                        let pr = (r * a + 127) / 255;
                        let pg = (g * a + 127) / 255;
                        let pb = (b * a + 127) / 255;
                        let argb_pre = (a << 24) | (pr << 16) | (pg << 8) | pb;
                        out.extend_from_slice(&argb_pre.to_ne_bytes());
                    }
                    (rb, out)
                }
                Content::Mask | Content::SubpixelMask => {
                    let mut out = image.data;
                    if self.aa_hint == AA_OFF {
                        for px in &mut out {
                            *px = if *px >= 128 { 255 } else { 0 };
                        }
                    }
                    (width, out)
                }
            };

            RasterizedGlyph {
                advance_x,
                advance_y,
                width,
                height,
                row_bytes,
                top_left_x,
                top_left_y,
                pixels,
            }
        })
    }
}

/// Applies `FreeType`'s `FT_LCD_FILTER_DEFAULT` 5-tap FIR filter (`[8, 77, 86, 77, 8] / 256`)
/// horizontally across a 3x-oversampled `Format::Alpha` mask, producing 3-byte-per-pixel spatial
/// subpixel masks (`[left, center, right]`) aligned to whole pixel boundaries.
fn filter_lcd_3x_alpha(
    alpha_3x: &[u8],
    sub_left: i32,
    sub_width: u32,
    height: u16,
) -> Option<(i32, u16, u16, Vec<u8>)> {
    const WEIGHTS: [u32; 5] = [8, 77, 86, 77, 8];
    let sub_w_usize = usize::try_from(sub_width).ok()?;
    let sub_w_i32 = i32::try_from(sub_width).ok()?;
    let h_usize = usize::from(height);
    if sub_w_usize == 0 || h_usize == 0 {
        return None;
    }

    // After 5-tap FIR (radius 2 subpixels), non-zero energy spans [sub_left - 2, sub_left + sub_w + 2).
    let px_left = sub_left.saturating_sub(2).div_euclid(3);
    let px_right = sub_left
        .saturating_add(sub_w_i32)
        .saturating_add(4)
        .div_euclid(3);
    let out_w_i32 = px_right.checked_sub(px_left)?;
    if out_w_i32 <= 0 {
        return None;
    }
    let out_w = u16::try_from(out_w_i32).ok()?;
    let out_rb = out_w.checked_mul(3)?;
    let out_rb_usize = usize::from(out_rb);
    let mut out = vec![0u8; out_rb_usize.checked_mul(h_usize)?];

    let origin_sub = px_left.saturating_mul(3);
    for row in 0..h_usize {
        let src_row_start = row * sub_w_usize;
        let out_row_start = row * out_rb_usize;
        for k in 0..out_rb_usize {
            let g_sub = origin_sub.saturating_add(i32::try_from(k).unwrap_or(0));
            let s_center = g_sub.saturating_sub(sub_left);
            let mut acc = 128u32;
            for (tap, &weight) in WEIGHTS.iter().enumerate() {
                let sample_idx = s_center + i32::try_from(tap).unwrap_or(0) - 2;
                if sample_idx >= 0
                    && let Ok(u_idx) = usize::try_from(sample_idx)
                    && u_idx < sub_w_usize
                    && let Some(&val) = alpha_3x.get(src_row_start + u_idx)
                {
                    acc += u32::from(val) * weight;
                }
            }
            if let Some(slot) = out.get_mut(out_row_start + k) {
                *slot = u8::try_from((acc >> 8).min(255)).unwrap_or(255);
            }
        }
    }
    Some((px_left, out_w, out_rb, out))
}

/// Flattens a quadratic Bézier curve `(p0, c, p1)` into line segments in `edges`.
fn flatten_quad(
    p0: (f32, f32),
    ctrl: (f32, f32),
    p1: (f32, f32),
    depth: u8,
    edges: &mut Vec<(f32, f32, f32, f32)>,
) {
    let mx = 0.5f32.mul_add(p0.0 + p1.0, -ctrl.0);
    let my = 0.5f32.mul_add(p0.1 + p1.1, -ctrl.1);
    if depth >= 6 || mx.mul_add(mx, my * my) <= 0.015 {
        if (p0.0 - p1.0).abs() > 1e-6 || (p0.1 - p1.1).abs() > 1e-6 {
            edges.push((p0.0, p0.1, p1.0, p1.1));
        }
        return;
    }
    let q0 = (f32::midpoint(p0.0, ctrl.0), f32::midpoint(p0.1, ctrl.1));
    let q1 = (f32::midpoint(ctrl.0, p1.0), f32::midpoint(ctrl.1, p1.1));
    let mid = (f32::midpoint(q0.0, q1.0), f32::midpoint(q0.1, q1.1));
    flatten_quad(p0, q0, mid, depth + 1, edges);
    flatten_quad(mid, q1, p1, depth + 1, edges);
}

/// Flattens a cubic Bézier curve `(p0, c1, c2, p1)` into line segments in `edges`.
fn flatten_cubic(
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p1: (f32, f32),
    depth: u8,
    edges: &mut Vec<(f32, f32, f32, f32)>,
) {
    let d1x = 3.0f32.mul_add(c1.0, -2.0f32.mul_add(p0.0, p1.0));
    let d1y = 3.0f32.mul_add(c1.1, -2.0f32.mul_add(p0.1, p1.1));
    let d2x = 3.0f32.mul_add(c2.0, -2.0f32.mul_add(p1.0, p0.0));
    let d2y = 3.0f32.mul_add(c2.1, -2.0f32.mul_add(p1.1, p0.1));
    let err = d1x.mul_add(d1x, d1y * d1y).max(d2x.mul_add(d2x, d2y * d2y));
    if depth >= 6 || err <= 0.15 {
        if (p0.0 - p1.0).abs() > 1e-6 || (p0.1 - p1.1).abs() > 1e-6 {
            edges.push((p0.0, p0.1, p1.0, p1.1));
        }
        return;
    }
    let a0 = (f32::midpoint(p0.0, c1.0), f32::midpoint(p0.1, c1.1));
    let a1 = (f32::midpoint(c1.0, c2.0), f32::midpoint(c1.1, c2.1));
    let a2 = (f32::midpoint(c2.0, p1.0), f32::midpoint(c2.1, p1.1));
    let b0 = (f32::midpoint(a0.0, a1.0), f32::midpoint(a0.1, a1.1));
    let b1 = (f32::midpoint(a1.0, a2.0), f32::midpoint(a1.1, a2.1));
    let mid = (f32::midpoint(b0.0, b1.0), f32::midpoint(b0.1, b1.1));
    flatten_cubic(p0, a0, b0, mid, depth + 1, edges);
    flatten_cubic(mid, b1, a2, p1, depth + 1, edges);
}

/// Rasterizes a hinted glyph outline in monochrome (`0` or `255`) using pixel-center non-zero
/// winding scan conversion plus horizontal and vertical dropout control (matching `FreeType`
/// `FT_RENDER_MODE_MONO`).
#[expect(clippy::too_many_lines)]
fn rasterize_mono_outline(
    outline: &swash::scale::outline::Outline,
    subpixel_offset: (f32, f32),
    advance_x: f32,
    advance_y: f32,
) -> Option<RasterizedGlyph> {
    if outline.points().is_empty() {
        return Some(RasterizedGlyph {
            advance_x,
            advance_y,
            width: 0,
            height: 0,
            row_bytes: 0,
            top_left_x: 0.0,
            top_left_y: 0.0,
            pixels: Vec::new(),
        });
    }

    let ox = subpixel_offset.0;
    let oy = subpixel_offset.1;
    let mut edges: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(outline.points().len() * 2);
    let mut cur = (0.0f32, 0.0f32);
    let mut start = (0.0f32, 0.0f32);
    for cmd in outline.path().commands() {
        match cmd {
            Command::MoveTo(p) => {
                cur = (p.x + ox, -p.y + oy);
                start = cur;
            }
            Command::LineTo(p) => {
                let next = (p.x + ox, -p.y + oy);
                if (cur.0 - next.0).abs() > 1e-6 || (cur.1 - next.1).abs() > 1e-6 {
                    edges.push((cur.0, cur.1, next.0, next.1));
                }
                cur = next;
            }
            Command::QuadTo(c, p) => {
                let ctrl = (c.x + ox, -c.y + oy);
                let next = (p.x + ox, -p.y + oy);
                flatten_quad(cur, ctrl, next, 0, &mut edges);
                cur = next;
            }
            Command::CurveTo(c1, c2, p) => {
                let ctrl1 = (c1.x + ox, -c1.y + oy);
                let ctrl2 = (c2.x + ox, -c2.y + oy);
                let next = (p.x + ox, -p.y + oy);
                flatten_cubic(cur, ctrl1, ctrl2, next, 0, &mut edges);
                cur = next;
            }
            Command::Close => {
                if (cur.0 - start.0).abs() > 1e-6 || (cur.1 - start.1).abs() > 1e-6 {
                    edges.push((cur.0, cur.1, start.0, start.1));
                }
                cur = start;
            }
        }
    }
    if edges.is_empty() {
        return None;
    }

    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(ax, ay, bx, by) in &edges {
        min_x = min_x.min(ax).min(bx);
        max_x = max_x.max(ax).max(bx);
        min_y = min_y.min(ay).min(by);
        max_y = max_y.max(ay).max(by);
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return None;
    }

    #[expect(clippy::cast_possible_truncation)]
    let x0 = min_x.floor() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let y0 = min_y.floor() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let x1 = max_x.ceil() as i32;
    #[expect(clippy::cast_possible_truncation)]
    let y1 = max_y.ceil() as i32;
    let width_i32 = (x1 - x0).max(0);
    let height_i32 = (y1 - y0).max(0);
    if width_i32 == 0 || height_i32 == 0 || width_i32 > 4096 || height_i32 > 4096 {
        return None;
    }
    let width = u16::try_from(width_i32).ok()?;
    let height = u16::try_from(height_i32).ok()?;
    let w_usize = usize::from(width);
    let h_usize = usize::from(height);
    let mut pixels = vec![0u8; w_usize.checked_mul(h_usize)?];
    let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(16);

    #[expect(clippy::cast_precision_loss)]
    let x0_f = x0 as f32;
    #[expect(clippy::cast_precision_loss)]
    let y0_f = y0 as f32;

    // Horizontal scanlines: pixel-center non-zero winding + horizontal dropout control.
    for row in 0..h_usize {
        #[expect(clippy::cast_precision_loss)]
        let cy = y0_f + (row as f32) + 0.5;
        crossings.clear();
        for &(ax, ay, bx, by) in &edges {
            if (ay <= cy && by > cy) || (by <= cy && ay > cy) {
                let t = (cy - ay) / (by - ay);
                let x_hit = t.mul_add(bx - ax, ax);
                let dir = if by > ay { 1 } else { -1 };
                crossings.push((x_hit, dir));
            }
        }
        crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut winding = 0i32;
        let mut span_start = 0.0f32;
        for &(x_hit, dir) in &crossings {
            let prev = winding;
            winding += dir;
            if prev == 0 && winding != 0 {
                span_start = x_hit;
            } else if prev != 0 && winding == 0 && x_hit > span_start {
                #[expect(clippy::cast_possible_truncation)]
                let c0 = ((span_start - x0_f - 0.5).ceil() as i32).max(0);
                #[expect(clippy::cast_possible_truncation)]
                let c1 = ((x_hit - x0_f - 0.5).floor() as i32).min(width_i32 - 1);
                if c0 <= c1 {
                    for col in c0..=c1 {
                        if let Ok(uc) = usize::try_from(col)
                            && let Some(slot) = pixels.get_mut(row * w_usize + uc)
                        {
                            *slot = 255;
                        }
                    }
                } else if x_hit - span_start > 0.05 {
                    #[expect(clippy::cast_possible_truncation)]
                    let mid = ((f32::midpoint(span_start, x_hit) - x0_f).floor() as i32)
                        .clamp(0, width_i32 - 1);
                    if let Ok(uc) = usize::try_from(mid)
                        && let Some(slot) = pixels.get_mut(row * w_usize + uc)
                    {
                        *slot = 255;
                    }
                }
            }
        }
    }

    // Vertical dropout control: preserve thin horizontal bars/crossbars (e.g. 'e', 'H', 't').
    for col in 0..w_usize {
        #[expect(clippy::cast_precision_loss)]
        let cx = x0_f + (col as f32) + 0.5;
        crossings.clear();
        for &(ax, ay, bx, by) in &edges {
            if (ax <= cx && bx > cx) || (bx <= cx && ax > cx) {
                let t = (cx - ax) / (bx - ax);
                let y_hit = t.mul_add(by - ay, ay);
                let dir = if bx > ax { 1 } else { -1 };
                crossings.push((y_hit, dir));
            }
        }
        crossings.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut winding = 0i32;
        let mut span_start = 0.0f32;
        for &(y_hit, dir) in &crossings {
            let prev = winding;
            winding += dir;
            if prev == 0 && winding != 0 {
                span_start = y_hit;
            } else if prev != 0 && winding == 0 && y_hit > span_start {
                #[expect(clippy::cast_possible_truncation)]
                let r0 = ((span_start - y0_f - 0.5).ceil() as i32).max(0);
                #[expect(clippy::cast_possible_truncation)]
                let r1 = ((y_hit - y0_f - 0.5).floor() as i32).min(height_i32 - 1);
                if r0 > r1 && y_hit - span_start > 0.05 {
                    #[expect(clippy::cast_possible_truncation)]
                    let mid = ((f32::midpoint(span_start, y_hit) - y0_f).floor() as i32)
                        .clamp(0, height_i32 - 1);
                    if let Ok(ur) = usize::try_from(mid)
                        && let Some(slot) = pixels.get_mut(ur * w_usize + col)
                    {
                        *slot = 255;
                    }
                }
            }
        }
    }

    Some(RasterizedGlyph {
        advance_x,
        advance_y,
        width,
        height,
        row_bytes: width,
        top_left_x: x0_f,
        top_left_y: y0_f,
        pixels,
    })
}

/// Rasterizes a glyph and writes its contiguous `GlyphInfo + pixels` block into VM native memory.
///
/// # Errors
///
/// Returns an error if native memory allocation fails.
pub(crate) fn rasterize_to_glyph_info_ptr<V: VM + ?Sized>(
    vm: &V,
    ctx: &ScalerContext,
    glyph_code: i32,
    subpixel_offset: (f32, f32),
) -> Result<i64> {
    let Some(glyph_id) = ctx.resolve_glyph_id(glyph_code) else {
        return strikecache::invisible_glyph_pointer(vm);
    };
    let rasterized = ctx.rasterize_glyph(glyph_id, subpixel_offset);
    strikecache::write_glyph_info(
        vm,
        rasterized.advance_x,
        rasterized.advance_y,
        rasterized.width,
        rasterized.height,
        rasterized.row_bytes,
        rasterized.top_left_x,
        rasterized.top_left_y,
        &rasterized.pixels,
    )
}

#[cfg(test)]
mod tests {
    use super::super::{AA_ON, IDENTITY_2X2, TEST_FONT};
    use super::*;

    #[test]
    fn rectangular_glyph_preserves_metrics_under_scaling_and_rotation() {
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face");
        let glyph = face.map_char(u32::from('A'));
        assert_eq!(glyph, 2);
        let mut strike = ScalerContext {
            face: Arc::new(face),
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        assert_eq!(strike.glyph_advance(glyph, false), (12.0, 0.0));
        let (segments, points) = strike.glyph_outline(glyph, 3.0, 5.0);
        assert_eq!(segments.first(), Some(&SEG_MOVETO));
        assert_eq!(segments.last(), Some(&SEG_CLOSE));
        let vertices = points.as_chunks::<2>().0;
        for corner in [[4.0, 5.0], [4.0, -9.0], [14.0, -9.0], [14.0, 5.0]] {
            assert!(vertices.contains(&corner), "{vertices:?}");
        }
        assert!(strike.glyph_contour_point(glyph, 0).is_some());
        assert!(strike.glyph_contour_point(glyph, 10).is_none());
        let width = strike.glyph_outline_bounds(glyph)[2];
        strike.boldness = 1.8;
        assert!(strike.glyph_outline_bounds(glyph)[2] > width);
        strike.italic = 0.2;
        assert!(strike.glyph_outline_bounds(glyph)[2] > width);
        strike.glyph_tx = [0.0, 20.0, -20.0, 0.0];
        strike.boldness = 1.0;
        assert_eq!(strike.glyph_advance(glyph, false), (0.0, 12.0));
        strike.inv_dev_tx = [0.0, -1.0, 1.0, 0.0];
        assert_eq!(strike.glyph_advance(glyph, true), (12.0, 0.0));
    }

    #[test]
    fn raster_masks_preserve_monochrome_and_subpixel_coverage() {
        let face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face");
        let mut strike = ScalerContext {
            face: Arc::new(face),
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_OFF,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        let empty = strike.rasterize_glyph(1, (0.0, 0.0)); // space
        assert_eq!(empty.pixels.len(), 0);
        let mono = strike.rasterize_glyph(2, (0.25, 0.0));
        assert!(mono.pixels.contains(&255));
        assert!(mono.pixels.iter().all(|p| *p == 0 || *p == 255));
        assert_eq!(mono.row_bytes, mono.width);
        for (rgb, bgr) in [(AA_LCD_HRGB, AA_LCD_HBGR), (AA_LCD_VRGB, AA_LCD_VBGR)] {
            strike.aa_hint = rgb;
            let forward = strike.rasterize_glyph(2, (0.25, 0.0));
            strike.aa_hint = bgr;
            let reverse = strike.rasterize_glyph(2, (0.25, 0.0));
            assert!(forward.width > 0);
            assert_eq!(forward.row_bytes, forward.width * 3);
            assert_eq!(
                forward.pixels.len(),
                usize::from(forward.row_bytes) * usize::from(forward.height)
            );
            // GlyphList selects RGB or BGR at composition time and shares the strike.
            assert_eq!(forward.pixels, reverse.pixels);
            assert!(
                forward
                    .pixels
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .any(|[r, _, b]| r != b)
            );
        }
    }

    #[test]
    fn scaler_metrics_bold_italic_outline_and_resolution_edges() {
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face"));
        let glyph = face.map_char(u32::from('A'));

        // point_size fallback when sy == 0
        let horiz = ScalerContext {
            face: Arc::clone(&face),
            glyph_tx: [16.0, 0.0, 0.0, 0.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        assert!((horiz.point_size() - 16.0).abs() < 1e-6);

        // resolve_glyph_id: invisible, negative (-codepoint), positive
        assert_eq!(None, horiz.resolve_glyph_id(INVISIBLE_GLYPH_THRESHOLD));
        assert_eq!(Some(glyph), horiz.resolve_glyph_id(-i32::from(b'A')));
        assert_eq!(Some(glyph), horiz.resolve_glyph_id(i32::from(glyph)));

        // compute_strike_metrics: unit_em_only=true, fm_hint=FM_OFF upright, fm_hint=ON
        let unit = horiz.compute_strike_metrics(true);
        assert!(unit.ascent_y < 0.0);
        let scaled = ScalerContext {
            face: Arc::clone(&face),
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: 2, // FM_ON
            boldness: 1.8,
            italic: 0.25,
        };
        let fm_on_metrics = scaled.compute_strike_metrics(false);
        assert!(fm_on_metrics.ascent_y < 0.0);
        let mut fm_off = scaled.clone();
        fm_off.fm_hint = FM_OFF;
        let fm_off_metrics = fm_off.compute_strike_metrics(false);
        assert!(fm_off_metrics.ascent_y < 0.0);

        // glyph_advance with boldness > 1.01
        let (adv_x, _) = scaled.glyph_advance(glyph, false);
        assert!(adv_x > 12.0);

        // glyph_outline with boldness + italic, and with invalid glyph id
        let (types, coords) = scaled.glyph_outline(glyph, 0.0, 0.0);
        assert!(!types.is_empty() && !coords.is_empty());
        let (empty_t, empty_c) = scaled.glyph_outline(9_999, 0.0, 0.0);
        assert!(empty_t.is_empty() && empty_c.is_empty());

        // glyph_outline_bounds on space (empty points) and invalid glyph id
        assert_eq!(
            [0.0f32; 4].map(f32::to_bits),
            scaled.glyph_outline_bounds(1).map(f32::to_bits)
        );
        assert_eq!(
            [0.0f32; 4].map(f32::to_bits),
            scaled.glyph_outline_bounds(9_999).map(f32::to_bits)
        );

        // glyph_contour_point with boldness + italic
        assert!(scaled.glyph_contour_point(glyph, 0).is_some());
    }

    #[test]
    fn scaler_rasterize_modes_dropouts_and_curve_flattening() {
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face"));
        let glyph = face.map_char(u32::from('A'));

        // Non-finite point size -> empty raster
        let nan_ctx = ScalerContext {
            face: Arc::clone(&face),
            glyph_tx: [f64::NAN, 0.0, 0.0, f64::NAN],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        assert_eq!(0, nan_ctx.rasterize_glyph(glyph, (0.0, 0.0)).width);

        // AA_OFF + bold + italic, LCD + bold + italic, AA_ON + bold + italic, and space/invalid
        for hint in [AA_OFF, AA_LCD_HRGB, AA_ON] {
            let ctx = ScalerContext {
                face: Arc::clone(&face),
                glyph_tx: [20.0, 0.0, 0.0, 20.0],
                inv_dev_tx: IDENTITY_2X2,
                aa_hint: hint,
                fm_hint: FM_OFF,
                boldness: 1.8,
                italic: 0.25,
            };
            let g = ctx.rasterize_glyph(glyph, (0.0, 0.0));
            assert!(g.width > 0 && g.height > 0);
            assert_eq!(0, ctx.rasterize_glyph(1, (0.0, 0.0)).width);
            assert_eq!(0, ctx.rasterize_glyph(9_999, (0.0, 0.0)).width);
        }

        // Thin horizontal and vertical sub-pixel stems trigger mono dropout control
        for tx in [[0.6, 0.0, 0.0, 20.0], [20.0, 0.0, 0.0, 0.6]] {
            let thin = ScalerContext {
                face: Arc::clone(&face),
                glyph_tx: tx,
                inv_dev_tx: IDENTITY_2X2,
                aa_hint: AA_OFF,
                fm_hint: 2,
                boldness: 1.0,
                italic: 0.0,
            };
            let g = thin.rasterize_glyph(glyph, (0.0, 0.0));
            assert!(g.pixels.contains(&255));
        }

        // Oversized width (>4096) makes rasterize_mono_outline return None and falls through to
        // Content::Mask thresholding for AA_OFF.
        let wide_mono = ScalerContext {
            face: Arc::clone(&face),
            glyph_tx: [9_000.0, 0.0, 0.0, 4.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_OFF,
            fm_hint: 2,
            boldness: 1.0,
            italic: 0.0,
        };
        let _ = wide_mono.rasterize_glyph(glyph, (0.0, 0.0));

        // Direct unit tests for filter_lcd_3x_alpha error cases, flatten_quad, and flatten_cubic
        assert!(filter_lcd_3x_alpha(&[], 0, 0, 1).is_none());
        assert!(filter_lcd_3x_alpha(&[255], 0, 1, 0).is_none());

        let mut edges = Vec::new();
        flatten_quad((0.0, 0.0), (5.0, 10.0), (10.0, 0.0), 0, &mut edges);
        assert!(edges.len() > 2);
        edges.clear();
        flatten_cubic(
            (0.0, 0.0),
            (3.0, 12.0),
            (7.0, -12.0),
            (10.0, 0.0),
            0,
            &mut edges,
        );
        assert!(edges.len() > 2);
    }

    #[tokio::test]
    async fn test_rasterize_to_glyph_info_ptr_normal_and_invisible() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face"));
        let ctx = ScalerContext {
            face,
            glyph_tx: [16.0, 0.0, 0.0, 16.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_ON,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        let inv_ptr =
            rasterize_to_glyph_info_ptr(vm.as_ref(), &ctx, INVISIBLE_GLYPH_THRESHOLD, (0.0, 0.0))?;
        assert!(inv_ptr != 0);
        let vis_ptr = rasterize_to_glyph_info_ptr(vm.as_ref(), &ctx, 2, (0.0, 0.0))?;
        assert!(vis_ptr != 0);
        Ok(())
    }

    #[test]
    fn scaler_handles_quadratic_curve_outline_and_mono_raster() {
        // Patch point 1 flag of glyph 2 in TEST_FONT (glyf off 328 + loca[2] 36 + hdr 14 + 1 = 379)
        // from on-curve (0x01) to off-curve (0x00) to produce a Command::QuadTo outline.
        let mut quad_font = TEST_FONT.to_vec();
        if let Some(flag) = quad_font.get_mut(379) {
            *flag = 0x00;
        }
        let quad_face = Arc::new(FontFace::from_bytes(Arc::from(quad_font), 0).expect("quad face"));
        let quad_ctx = ScalerContext {
            face: quad_face,
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_OFF,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        let (types, _coords) = quad_ctx.glyph_outline(2, 0.0, 0.0);
        assert!(types.contains(&SEG_QUADTO));
        let mono_quad = quad_ctx.rasterize_glyph(2, (0.0, 0.0));
        assert!(mono_quad.width > 0 && mono_quad.pixels.contains(&255));
    }

    fn append_sfnt_tables(base: &[u8], extra: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
        let num_old = usize::from(u16::from_be_bytes([
            base.get(4).copied().unwrap_or(0),
            base.get(5).copied().unwrap_or(0),
        ]));
        let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num_old + extra.len());
        for i in 0..num_old {
            let r = 12 + i * 16;
            if let Some(rec) = base.get(r..r + 16)
                && let (Ok(tag), Ok(off_b), Ok(len_b)) = (
                    <[u8; 4]>::try_from(rec.get(0..4).unwrap_or_default()),
                    <[u8; 4]>::try_from(rec.get(8..12).unwrap_or_default()),
                    <[u8; 4]>::try_from(rec.get(12..16).unwrap_or_default()),
                )
            {
                let off = usize::try_from(u32::from_be_bytes(off_b)).unwrap_or(0);
                let len = usize::try_from(u32::from_be_bytes(len_b)).unwrap_or(0);
                if let Some(data) = base.get(off..off + len) {
                    tables.push((tag, data.to_vec()));
                }
            }
        }
        tables.extend(extra);
        tables.sort_by_key(|(t, _)| *t);

        let mut sfnt = Vec::new();
        sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        sfnt.extend_from_slice(&u16::try_from(tables.len()).expect("nt").to_be_bytes());
        sfnt.extend_from_slice(&[0u8; 6]);
        let mut cur = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            sfnt.extend_from_slice(tag);
            sfnt.extend_from_slice(&0u32.to_be_bytes());
            sfnt.extend_from_slice(&u32::try_from(cur).expect("off").to_be_bytes());
            sfnt.extend_from_slice(&u32::try_from(data.len()).expect("len").to_be_bytes());
            cur += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            sfnt.extend_from_slice(data);
            let pad = (4 - (data.len() & 3)) & 3;
            sfnt.resize(sfnt.len() + pad, 0);
        }
        sfnt
    }

    #[test]
    fn scaler_rasterizes_colr_cpal_color_glyph() {
        let colr: Vec<u8> = [
            0u16.to_be_bytes().as_slice(),
            1u16.to_be_bytes().as_slice(),
            14u32.to_be_bytes().as_slice(),
            20u32.to_be_bytes().as_slice(),
            1u16.to_be_bytes().as_slice(),
            2u16.to_be_bytes().as_slice(),
            0u16.to_be_bytes().as_slice(),
            1u16.to_be_bytes().as_slice(),
            2u16.to_be_bytes().as_slice(),
            0u16.to_be_bytes().as_slice(),
        ]
        .concat();
        let cpal: Vec<u8> = [
            0u16.to_be_bytes().as_slice(),
            1u16.to_be_bytes().as_slice(),
            1u16.to_be_bytes().as_slice(),
            1u16.to_be_bytes().as_slice(),
            14u32.to_be_bytes().as_slice(),
            0u16.to_be_bytes().as_slice(),
            &[0x20u8, 0x80, 0xFF, 0xC0],
        ]
        .concat();
        let colr_sfnt = append_sfnt_tables(TEST_FONT, vec![(*b"COLR", colr), (*b"CPAL", cpal)]);
        let color_face =
            Arc::new(FontFace::from_bytes(Arc::from(colr_sfnt), 0).expect("color face"));
        let color_ctx = ScalerContext {
            face: color_face,
            glyph_tx: [20.0, 0.0, 0.0, 20.0],
            inv_dev_tx: IDENTITY_2X2,
            aa_hint: AA_LCD_HRGB,
            fm_hint: FM_OFF,
            boldness: 1.0,
            italic: 0.0,
        };
        let colored = color_ctx.rasterize_glyph(2, (0.0, 0.0));
        assert!(colored.width > 0);
        assert_eq!(colored.row_bytes, colored.width * 4);
    }
}
