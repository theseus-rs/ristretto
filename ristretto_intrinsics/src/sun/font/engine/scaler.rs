//! Glyph metrics, vector outline extraction, and bitmap/subpixel rasterization via `swash`.

#![forbid(unsafe_code)]

use super::face::FontFace;
use super::{
    AA_LCD_HBGR, AA_LCD_HRGB, AA_LCD_VBGR, AA_LCD_VRGB, AA_OFF, FM_OFF, INVISIBLE_GLYPH_THRESHOLD,
};
use crate::sun::font::strikecache;
use ristretto_types::{Result, VM};
use std::sync::Arc;
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Command, Format, PathData, Transform, Vector};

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
        let mut scale_ctx = ScaleContext::new();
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
    }

    /// Returns the `Java2D` Y-down bounding box `[x, y, width, height]` of `glyph_id`'s outline.
    #[must_use]
    pub(crate) fn glyph_outline_bounds(&self, glyph_id: u16) -> [f32; 4] {
        let Some(font_ref) = self.face.as_font_ref() else {
            return [0.0; 4];
        };
        let pt_size = self.point_size();
        let mut scale_ctx = ScaleContext::new();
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
        let mut scale_ctx = ScaleContext::new();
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
        let is_bgr = matches!(self.aa_hint, AA_LCD_HBGR | AA_LCD_VBGR);
        let format = if is_lcd {
            if is_bgr {
                Format::subpixel_bgra()
            } else {
                Format::Subpixel
            }
        } else {
            Format::Alpha
        };

        let mut scale_ctx = ScaleContext::new();
        let hint = self.aa_hint == AA_OFF && Self::is_upright(self.glyph_tx);
        #[expect(clippy::cast_possible_truncation)]
        let mut scaler = scale_ctx
            .builder(font_ref)
            .size(pt_size as f32)
            .hint(hint)
            .build();
        let sources = [
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
            Source::Bitmap(StrikeWith::BestFit),
        ];
        let mut renderer = Render::new(&sources);
        renderer.format(format);
        renderer.offset(Vector::new(subpixel_offset.0, -subpixel_offset.1));
        let embolden = self.embolden_strength(pt_size);
        if embolden > 0.0 {
            renderer.embolden(embolden);
        }
        if let Some(tx) = self.normalized_zeno_transform(pt_size) {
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
        let (Ok(width), Ok(height)) = (u16::try_from(img_width), u16::try_from(img_height)) else {
            return empty;
        };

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
            Content::SubpixelMask => {
                // Convert 4-byte RGBA subpixel mask into OpenJDK's 3-byte RGB (or BGR) LCD mask.
                let Some(rb) = width.checked_mul(3) else {
                    return empty;
                };
                let mut out = Vec::with_capacity(usize::from(rb) * usize::from(height));
                for chunk in image.data.as_chunks::<4>().0 {
                    let c0 = chunk.first().copied().unwrap_or(0);
                    let c1 = chunk.get(1).copied().unwrap_or(0);
                    let c2 = chunk.get(2).copied().unwrap_or(0);
                    if is_bgr {
                        out.push(c2);
                        out.push(c1);
                        out.push(c0);
                    } else {
                        out.push(c0);
                        out.push(c1);
                        out.push(c2);
                    }
                }
                (rb, out)
            }
            Content::Mask => {
                let mut out = image.data;
                if self.aa_hint == AA_OFF {
                    for px in &mut out {
                        *px = if *px >= 128 { 255 } else { 0 };
                    }
                }
                (width, out)
            }
        };

        #[expect(clippy::cast_precision_loss)]
        let top_left_x = image.placement.left as f32;
        #[expect(clippy::cast_precision_loss)]
        let top_left_y = -(image.placement.top as f32);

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
    }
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
}
