//! Clip regions, Porter-Duff and XOR compositing, and `SunGraphics2D` drawing context extraction.

#![forbid(unsafe_code)]

use ristretto_classloader::Value;
use ristretto_types::{Rect, Result};

/// `AlphaComposite` rule constants.
pub(crate) const RULE_CLEAR: i32 = 1;
pub(crate) const RULE_SRC: i32 = 2;
pub(crate) const RULE_SRC_OVER: i32 = 3;
pub(crate) const RULE_DST_OVER: i32 = 4;
pub(crate) const RULE_SRC_IN: i32 = 5;
pub(crate) const RULE_DST_IN: i32 = 6;
pub(crate) const RULE_SRC_OUT: i32 = 7;
pub(crate) const RULE_DST_OUT: i32 = 8;
pub(crate) const RULE_DST: i32 = 9;
pub(crate) const RULE_SRC_ATOP: i32 = 10;
pub(crate) const RULE_DST_ATOP: i32 = 11;
pub(crate) const RULE_XOR: i32 = 12;

/// Extracted clip region from `sun.java2d.pipe.Region`.
#[derive(Clone, Debug)]
pub(crate) struct ClipRegion {
    pub lox: i32,
    pub loy: i32,
    pub hix: i32,
    pub hiy: i32,
    /// Explicit clipped rectangles `[x0, y0, x1, y1]` when `Region.bands != null`.
    pub rects: Option<Vec<[i32; 4]>>,
}

impl ClipRegion {
    #[must_use]
    pub(crate) fn unbounded() -> Self {
        Self {
            lox: i32::MIN,
            loy: i32::MIN,
            hix: i32::MAX,
            hiy: i32::MAX,
            rects: None,
        }
    }

    #[must_use]
    pub(crate) fn empty() -> Self {
        Self {
            lox: 0,
            loy: 0,
            hix: 0,
            hiy: 0,
            rects: None,
        }
    }

    /// Reads a `sun/java2d/pipe/Region` Java object into a `ClipRegion`.
    ///
    /// # Errors
    ///
    /// Returns an error if field extraction fails unexpectedly.
    pub(crate) fn from_region_value(region: &Value) -> Result<Self> {
        if region.is_null() {
            return Ok(Self::unbounded());
        }
        let obj = region.as_object_ref()?;
        let lox = obj
            .value("lox")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let loy = obj
            .value("loy")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let hix = obj
            .value("hix")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        let hiy = obj
            .value("hiy")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(0);
        if lox >= hix || loy >= hiy {
            return Ok(Self::empty());
        }
        let bands_val = obj.value("bands").unwrap_or_else(|_| Value::null());
        if bands_val.is_null() {
            return Ok(Self {
                lox,
                loy,
                hix,
                hiy,
                rects: None,
            });
        }
        let end_index = usize::try_from(
            obj.value("endIndex")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0)
                .max(0),
        )
        .unwrap_or(0);
        let bands = bands_val.as_int_vec_ref()?;
        let limit = end_index.min(bands.len());
        let mut rects = Vec::new();
        let mut idx = 0usize;
        while idx + 2 < limit {
            let y0 = bands.get(idx).copied().unwrap_or(0);
            let y1 = bands.get(idx + 1).copied().unwrap_or(0);
            let n = usize::try_from(bands.get(idx + 2).copied().unwrap_or(0).max(0)).unwrap_or(0);
            idx += 3;
            for k in 0..n {
                let x_idx = idx + k * 2;
                if x_idx + 1 >= limit {
                    break;
                }
                let x0 = bands.get(x_idx).copied().unwrap_or(0);
                let x1 = bands.get(x_idx + 1).copied().unwrap_or(0);
                if x0 < x1 && y0 < y1 {
                    rects.push([x0, y0, x1, y1]);
                }
            }
            idx = idx.saturating_add(n.saturating_mul(2));
        }
        Ok(Self {
            lox,
            loy,
            hix,
            hiy,
            rects: Some(rects),
        })
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.lox >= self.hix || self.loy >= self.hiy
    }

    #[must_use]
    pub(crate) fn contains(&self, x: i32, y: i32) -> bool {
        if x < self.lox || x >= self.hix || y < self.loy || y >= self.hiy {
            return false;
        }
        match &self.rects {
            None => true,
            Some(rects) => rects
                .iter()
                .any(|&[x0, y0, x1, y1]| x >= x0 && x < x1 && y >= y0 && y < y1),
        }
    }

    /// Clips `[x0, y0, x1, y1]` against `[0, 0, width, height]` and this clip's bounding box,
    /// returning `Some(([rx0, ry0, rx1, ry1], dirty_rect))` if non-empty.
    #[must_use]
    pub(crate) fn clipped_bounds(
        &self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        width: usize,
        height: usize,
    ) -> Option<([i32; 4], Rect)> {
        let max_x = i32::try_from(width).unwrap_or(i32::MAX);
        let max_y = i32::try_from(height).unwrap_or(i32::MAX);
        let rx0 = x0.max(0).max(self.lox);
        let ry0 = y0.max(0).max(self.loy);
        let rx1 = x1.min(max_x).min(self.hix);
        let ry1 = y1.min(max_y).min(self.hiy);
        if rx0 >= rx1 || ry0 >= ry1 {
            return None;
        }
        let dirty = Rect::new(
            rx0,
            ry0,
            (rx1 - rx0).cast_unsigned(),
            (ry1 - ry0).cast_unsigned(),
        );
        Some(([rx0, ry0, rx1, ry1], dirty))
    }

    /// Invokes `f(rx0, ry0, rx1, ry1)` for every non-empty intersection rectangle between this clip
    /// region and `[x0, y0, x1, y1]`.
    pub(crate) fn for_each_clipped_rect(
        &self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        mut f: impl FnMut(i32, i32, i32, i32),
    ) {
        let bx0 = x0.max(self.lox);
        let by0 = y0.max(self.loy);
        let bx1 = x1.min(self.hix);
        let by1 = y1.min(self.hiy);
        if bx0 >= bx1 || by0 >= by1 {
            return;
        }
        match &self.rects {
            None => f(bx0, by0, bx1, by1),
            Some(rects) => {
                for &[cx0, cy0, cx1, cy1] in rects {
                    let ix0 = bx0.max(cx0);
                    let iy0 = by0.max(cy0);
                    let ix1 = bx1.min(cx1);
                    let iy1 = by1.min(cy1);
                    if ix0 < ix1 && iy0 < iy1 {
                        f(ix0, iy0, ix1, iy1);
                    }
                }
            }
        }
    }
}

/// Active compositing operation (`AlphaComposite` or `XORComposite`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum CompositeOp {
    Alpha { rule: i32, extra_alpha: f32 },
    Xor { xor_pixel: i32, alpha_mask: i32 },
}

impl Default for CompositeOp {
    fn default() -> Self {
        Self::Alpha {
            rule: RULE_SRC_OVER,
            extra_alpha: 1.0,
        }
    }
}

impl CompositeOp {
    /// Extracts a `CompositeOp` from a `java/awt/Composite` object (`AlphaComposite` or `XORComposite`).
    #[must_use]
    pub(crate) fn from_composite_value(comp: &Value) -> Self {
        if comp.is_null() {
            return Self::default();
        }
        let Ok(obj) = comp.as_object_ref() else {
            return Self::default();
        };
        let class_name = obj.class().name();
        if class_name == "sun/java2d/loops/XORComposite" {
            let xor_pixel = obj
                .value("xorPixel")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0);
            let alpha_mask = obj
                .value("alphaMask")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .unwrap_or(0);
            return Self::Xor {
                xor_pixel,
                alpha_mask,
            };
        }
        let rule = obj
            .value("rule")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(RULE_SRC_OVER);
        let extra_alpha = obj
            .value("extraAlpha")
            .ok()
            .and_then(|v| v.as_f32().ok())
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        Self::Alpha { rule, extra_alpha }
    }

    /// Returns `true` when this composite is `AlphaComposite.Src` with full `extra_alpha == 1.0`.
    #[inline]
    #[must_use]
    pub(crate) fn is_opaque_src(self) -> bool {
        matches!(
            self,
            Self::Alpha {
                rule: RULE_SRC,
                extra_alpha,
            } if (extra_alpha - 1.0).abs() < 1e-6
        )
    }

    /// Returns `true` when this composite is `AlphaComposite.SrcOver` with `extra_alpha == 1.0`.
    #[inline]
    #[must_use]
    pub(crate) fn is_full_src_over(self) -> bool {
        matches!(
            self,
            Self::Alpha {
                rule: RULE_SRC_OVER,
                extra_alpha,
            } if (extra_alpha - 1.0).abs() < 1e-6
        )
    }

    /// If this composite is `AlphaComposite.SrcOver`, returns the effective source alpha
    /// (`0..=255`) for `src_argb` after applying `extra_alpha`.
    #[inline]
    #[must_use]
    pub(crate) fn effective_src_over_alpha(self, src_argb: u32) -> Option<u32> {
        let Self::Alpha {
            rule: RULE_SRC_OVER,
            extra_alpha,
        } = self
        else {
            return None;
        };
        let sa = src_argb >> 24;
        if (extra_alpha - 1.0).abs() < 1e-6 {
            return Some(sa);
        }
        if extra_alpha <= 0.0 || sa == 0 {
            return Some(0);
        }
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss
        )]
        let eff = f32::mul_add(sa as f32, extra_alpha, 0.5).clamp(0.0, 255.0) as u32;
        Some(eff)
    }

    /// Blends `src_argb` onto `dst_argb` using Porter-Duff compositing with optional mask `cov`
    /// (`0..=255`).
    #[inline]
    #[must_use]
    pub(crate) fn blend_argb(self, src_argb: u32, dst_argb: u32, cov: u8) -> u32 {
        if cov == 0 {
            return dst_argb;
        }
        match self {
            Self::Xor {
                xor_pixel,
                alpha_mask,
            } => {
                if cov < 128 {
                    return dst_argb;
                }
                let mask = alpha_mask.cast_unsigned();
                let xored = dst_argb ^ src_argb ^ xor_pixel.cast_unsigned();
                (dst_argb & mask) | (xored & !mask)
            }
            Self::Alpha { rule, extra_alpha } => {
                // Fast paths for common opaque and integer SRC_OVER operations.
                if rule == RULE_SRC_OVER {
                    if (extra_alpha - 1.0).abs() < 1e-6 {
                        return src_over_argb_cov(src_argb, dst_argb, cov);
                    }
                    let Some(eff_sa) = self.effective_src_over_alpha(src_argb) else {
                        return dst_argb;
                    };
                    if eff_sa == 0 {
                        return dst_argb;
                    }
                    return src_over_argb_cov(
                        (eff_sa << 24) | (src_argb & 0x00FF_FFFF),
                        dst_argb,
                        cov,
                    );
                }
                if (extra_alpha - 1.0).abs() < 1e-6 && cov == 255 {
                    match rule {
                        RULE_SRC => return src_argb,
                        RULE_DST => return dst_argb,
                        RULE_CLEAR => return 0,
                        _ => {}
                    }
                }
                porter_duff_blend(rule, extra_alpha, src_argb, dst_argb, cov)
            }
        }
    }
}

#[inline]
#[must_use]
fn byte_to_unit_f32(v: u32) -> f32 {
    f32::from(u8::try_from(v & 0xFF).unwrap_or(0)) / 255.0
}

#[inline]
#[must_use]
fn porter_duff_blend(rule: i32, extra_alpha: f32, src_argb: u32, dst_argb: u32, cov: u8) -> u32 {
    let sa = byte_to_unit_f32(src_argb >> 24) * extra_alpha;
    let sr = byte_to_unit_f32(src_argb >> 16) * sa;
    let sg = byte_to_unit_f32(src_argb >> 8) * sa;
    let sb = byte_to_unit_f32(src_argb) * sa;

    let da = byte_to_unit_f32(dst_argb >> 24);
    let dr = byte_to_unit_f32(dst_argb >> 16) * da;
    let dg = byte_to_unit_f32(dst_argb >> 8) * da;
    let db = byte_to_unit_f32(dst_argb) * da;

    let (fs, fd) = match rule {
        RULE_CLEAR => (0.0, 0.0),
        RULE_SRC => (1.0, 0.0),
        RULE_DST => (0.0, 1.0),
        RULE_DST_OVER => (1.0 - da, 1.0),
        RULE_SRC_IN => (da, 0.0),
        RULE_DST_IN => (0.0, sa),
        RULE_SRC_OUT => (1.0 - da, 0.0),
        RULE_DST_OUT => (0.0, 1.0 - sa),
        RULE_SRC_ATOP => (da, 1.0 - sa),
        RULE_DST_ATOP => (1.0 - da, sa),
        RULE_XOR => (1.0 - da, 1.0 - sa),
        _ => (1.0, 1.0 - sa),
    };

    let ca = da.mul_add(fd, sa * fs).clamp(0.0, 1.0);
    let cr = dr.mul_add(fd, sr * fs).clamp(0.0, 1.0);
    let cg = dg.mul_add(fd, sg * fs).clamp(0.0, 1.0);
    let cb = db.mul_add(fd, sb * fs).clamp(0.0, 1.0);

    let (out_alpha, out_red, out_green, out_blue) = if cov == 255 {
        (ca, cr, cg, cb)
    } else {
        let m = f32::from(cov) / 255.0;
        let inv_m = 1.0 - m;
        (
            ca.mul_add(m, da * inv_m),
            cr.mul_add(m, dr * inv_m),
            cg.mul_add(m, dg * inv_m),
            cb.mul_add(m, db * inv_m),
        )
    };

    if out_alpha <= 1e-6 {
        return 0;
    }
    let inv_oa = 1.0 / out_alpha;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ia = f32::mul_add(out_alpha.clamp(0.0, 1.0), 255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ir = f32::mul_add((out_red * inv_oa).clamp(0.0, 1.0), 255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ig = f32::mul_add((out_green * inv_oa).clamp(0.0, 1.0), 255.0, 0.5) as u32;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let ib = f32::mul_add((out_blue * inv_oa).clamp(0.0, 1.0), 255.0, 0.5) as u32;
    (ia << 24) | (ir << 16) | (ig << 8) | ib
}

/// Exact integer Porter-Duff `SRC_OVER` (`extra_alpha == 1.0`) blending with mask coverage `cov`.
#[inline]
#[must_use]
pub(crate) fn src_over_argb_cov(src_argb: u32, dst_argb: u32, cov: u8) -> u32 {
    if cov == 0 {
        return dst_argb;
    }
    let sa = src_argb >> 24;
    if sa == 0 {
        return dst_argb;
    }
    let eff_sa = if cov == 255 {
        sa
    } else if sa == 255 {
        u32::from(cov)
    } else {
        (sa * u32::from(cov) + 127) / 255
    };
    if eff_sa == 0 {
        return dst_argb;
    }
    if eff_sa == 255 {
        return 0xFF00_0000 | (src_argb & 0x00FF_FFFF);
    }
    let da = dst_argb >> 24;
    if da == 0 {
        return (eff_sa << 24) | (src_argb & 0x00FF_FFFF);
    }
    let sr = (src_argb >> 16) & 0xFF;
    let sg = (src_argb >> 8) & 0xFF;
    let sb = src_argb & 0xFF;
    let dr = (dst_argb >> 16) & 0xFF;
    let dg = (dst_argb >> 8) & 0xFF;
    let db = dst_argb & 0xFF;
    if da == 255 {
        let inv = 255 - eff_sa;
        let tr = sr
            .wrapping_mul(eff_sa)
            .wrapping_add(dr.wrapping_mul(inv))
            .wrapping_add(128);
        let tg = sg
            .wrapping_mul(eff_sa)
            .wrapping_add(dg.wrapping_mul(inv))
            .wrapping_add(128);
        let tb = sb
            .wrapping_mul(eff_sa)
            .wrapping_add(db.wrapping_mul(inv))
            .wrapping_add(128);
        let nr = tr.wrapping_add(tr >> 8) >> 8;
        let ng = tg.wrapping_add(tg >> 8) >> 8;
        let nb = tb.wrapping_add(tb >> 8) >> 8;
        return 0xFF00_0000 | (nr << 16) | (ng << 8) | nb;
    }
    let inv = 255 - eff_sa;
    let sa_term = eff_sa * 255;
    let da_term = da * inv;
    let out_a_scaled = sa_term + da_term;
    let half = out_a_scaled >> 1;
    let oa = (out_a_scaled + 127) / 255;
    let nr = (sr * sa_term + dr * da_term + half) / out_a_scaled;
    let ng = (sg * sa_term + dg * da_term + half) / out_a_scaled;
    let nb = (sb * sa_term + db * da_term + half) / out_a_scaled;
    (oa << 24) | (nr << 16) | (ng << 8) | nb
}

/// Blends `src_argb` onto `bg_argb` using `SRC_OVER` (for `BlitBg`).
#[inline]
#[must_use]
pub(crate) fn blend_over_bg(src_argb: u32, bg_argb: u32) -> u32 {
    src_over_argb_cov(src_argb, bg_argb, 255)
}

/// Drawing parameters extracted from `sun.java2d.SunGraphics2D`.
#[derive(Clone, Debug)]
pub(crate) struct Sg2dDrawContext {
    pub color_argb: u32,
    pub raw_pixel: i32,
    pub composite: CompositeOp,
    pub clip: ClipRegion,
    pub lcd_contrast: i32,
}

impl Sg2dDrawContext {
    /// Extracts color, composite, clip region, and LCD contrast from `sg2d`.
    ///
    /// # Errors
    ///
    /// Returns an error if object field access fails.
    pub(crate) fn from_sg2d(sg2d: &Value, explicit_comp: Option<&Value>) -> Result<Self> {
        if sg2d.is_null() {
            return Ok(Self {
                color_argb: 0xFF00_0000,
                raw_pixel: 0,
                composite: explicit_comp
                    .map_or_else(CompositeOp::default, CompositeOp::from_composite_value),
                clip: ClipRegion::unbounded(),
                lcd_contrast: 140,
            });
        }
        let obj = sg2d.as_object_ref()?;
        let comp_val = match explicit_comp {
            Some(c) if !c.is_null() => c.clone(),
            _ => obj.value("composite").unwrap_or_else(|_| Value::null()),
        };
        let composite = CompositeOp::from_composite_value(&comp_val);

        // `SunGraphics2D.validateColor()` stores `foregroundColor.getRGB()` in `eargb`,
        // folding in `AlphaComposite.extraAlpha` when `extraAlpha < 1.0`. Subclasses such as
        // Nimbus `DerivedColor` override `getRGB()` to return `argbValue` while leaving
        // `java.awt.Color.value` at `0xFF000000`, so prefer `eargb` when `sg2d.composite`
        // has no extra alpha (avoiding double-applying `extraAlpha`), and read `argbValue`
        // before `value` when `extraAlpha < 1.0`.
        let sg2d_comp = match explicit_comp {
            Some(c) if !c.is_null() => {
                let own_val = obj.value("composite").unwrap_or_else(|_| Value::null());
                CompositeOp::from_composite_value(&own_val)
            }
            _ => composite,
        };
        let sg2d_has_extra_alpha = matches!(
            sg2d_comp,
            CompositeOp::Alpha { extra_alpha, .. } if (extra_alpha - 1.0).abs() >= 1e-6
        );
        let sg2d_is_clear = matches!(
            sg2d_comp,
            CompositeOp::Alpha {
                rule: RULE_CLEAR,
                ..
            }
        );

        let color_argb = if !sg2d_has_extra_alpha && !sg2d_is_clear {
            obj.value("eargb")
                .ok()
                .and_then(|v| v.as_i32().ok())
                .or_else(|| {
                    let fg = obj.value("foregroundColor").ok()?;
                    extract_color_argb(&fg, None)
                })
                .unwrap_or(-16_777_216)
                .cast_unsigned()
        } else {
            let eargb = obj.value("eargb").ok().and_then(|v| v.as_i32().ok());
            obj.value("foregroundColor")
                .ok()
                .and_then(|fg| extract_color_argb(&fg, eargb.map(|e| (e, sg2d_comp))))
                .or(eargb)
                .unwrap_or(-16_777_216)
                .cast_unsigned()
        };
        let raw_pixel = obj
            .value("pixel")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or_else(|| color_argb.cast_signed());

        let clip_val = obj
            .value("constrainClip")
            .ok()
            .filter(|v| !v.is_null())
            .or_else(|| obj.value("clipRegion").ok().filter(|v| !v.is_null()))
            .or_else(|| obj.value("devClip").ok().filter(|v| !v.is_null()))
            .unwrap_or_else(Value::null);
        let clip = ClipRegion::from_region_value(&clip_val)?;
        let lcd_contrast = obj
            .value("lcdTextContrast")
            .ok()
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(140)
            .clamp(100, 250);

        Ok(Self {
            color_argb,
            raw_pixel,
            composite,
            clip,
            lcd_contrast,
        })
    }
}

/// Extracts the un-multiplied ARGB value from a `java/awt/Color` instance (including Nimbus
/// `DerivedColor` and arbitrary subclasses overriding `getRGB()`).
fn extract_color_argb(
    color_val: &Value,
    eargb_and_comp: Option<(i32, CompositeOp)>,
) -> Option<i32> {
    if color_val.is_null() {
        return None;
    }
    let c = color_val.as_object_ref().ok()?;
    // Nimbus `DerivedColor` (and `DerivedColor$UIResource`) stores its computed RGB in
    // `argbValue` while leaving superclass `Color.value` at `0xFF000000`.
    if let Ok(argb) = c.value("argbValue").and_then(|v| v.as_i32()) {
        return Some(argb);
    }
    if matches!(
        c.class().name(),
        "java/awt/Color" | "javax/swing/plaf/ColorUIResource"
    ) {
        let v = c.value("value").ok()?;
        return v.as_i32().ok();
    }
    // Custom `Color` subclass with extraAlpha < 1.0: reconstruct RGB and original alpha
    // from `SunGraphics2D.eargb` where `validateColor()` already invoked `getRGB()`.
    if let Some((eargb_i32, CompositeOp::Alpha { extra_alpha, .. })) = eargb_and_comp
        && extra_alpha > 1e-6
    {
        let eargb = eargb_i32.cast_unsigned();
        let ea = u8::try_from(eargb >> 24).unwrap_or(0);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let orig_a = (f32::from(ea) / extra_alpha).round().clamp(0.0, 255.0) as u32;
        return Some(((orig_a << 24) | (eargb & 0x00FF_FFFF)).cast_signed());
    }
    let v = c.value("value").ok()?;
    v.as_i32().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_src_over_argb_cov_opaque_and_translucent() {
        // Opaque source overwrites destination when cov == 255.
        assert_eq!(
            src_over_argb_cov(0xFFD6_D9DF, 0xFF00_0000, 255),
            0xFFD6_D9DF
        );
        // Zero coverage preserves destination.
        assert_eq!(src_over_argb_cov(0xFFD6_D9DF, 0xFF11_2233, 0), 0xFF11_2233);
        // Half coverage of white over opaque black gives mid grey.
        assert_eq!(
            src_over_argb_cov(0xFFFF_FFFF, 0xFF00_0000, 128),
            0xFF80_8080
        );
        // Semi-transparent source over transparent destination keeps source RGB and effective alpha.
        assert_eq!(
            src_over_argb_cov(0x80FF_0000, 0x0000_0000, 255),
            0x80FF_0000
        );
        // Semi-transparent source over semi-transparent destination preserves non-zero alpha.
        let blended = src_over_argb_cov(0x80FF_0000, 0x8000_00FF, 255);
        assert_eq!(blended >> 24, 0xC0);
        assert_eq!((blended >> 16) & 0xFF, 0xAA);
        assert_eq!(blended & 0xFF, 0x55);
        assert_eq!(blend_over_bg(0x80FF_0000, 0xFF00_0000) >> 24, 0xFF);
    }

    #[test]
    fn test_all_porter_duff_rules_xor_and_clip_region() {
        let rules = [
            RULE_CLEAR,
            RULE_SRC,
            RULE_DST,
            RULE_SRC_OVER,
            RULE_DST_OVER,
            RULE_SRC_IN,
            RULE_DST_IN,
            RULE_SRC_OUT,
            RULE_DST_OUT,
            RULE_SRC_ATOP,
            RULE_DST_ATOP,
            RULE_XOR,
            99, // fallback arm
        ];
        for rule in rules {
            let full = CompositeOp::Alpha {
                rule,
                extra_alpha: 1.0,
            };
            let _ = full.blend_argb(0x80_CC_44_22, 0x80_22_44_CC, 255);
            let _ = full.blend_argb(0x80_CC_44_22, 0x80_22_44_CC, 128);
            let _ = full.blend_argb(0x80_CC_44_22, 0x80_22_44_CC, 0);
            let _ = full.blend_argb(0x00_00_00_00, 0x00_00_00_00, 255);
            let partial = CompositeOp::Alpha {
                rule,
                extra_alpha: 0.5,
            };
            let _ = partial.blend_argb(0xFF_CC_44_22, 0xFF_22_44_CC, 200);
            let zero = CompositeOp::Alpha {
                rule,
                extra_alpha: 0.0,
            };
            let _ = zero.blend_argb(0xFF_CC_44_22, 0xFF_22_44_CC, 255);
            let _ = partial.effective_src_over_alpha(0xFF_11_22_33);
            let _ = zero.effective_src_over_alpha(0xFF_11_22_33);
        }

        assert!(
            CompositeOp::Alpha {
                rule: RULE_SRC,
                extra_alpha: 1.0,
            }
            .is_opaque_src()
        );
        assert!(CompositeOp::default().is_full_src_over());
        assert_eq!(
            CompositeOp::default().effective_src_over_alpha(0x80_11_22_33),
            Some(0x80)
        );

        let xor = CompositeOp::Xor {
            xor_pixel: 0x00FF_00FF,
            alpha_mask: 0xFF00_0000u32.cast_signed(),
        };
        assert_eq!(
            xor.blend_argb(0xFF_11_22_33, 0xFF_44_55_66, 64),
            0xFF_44_55_66
        );
        assert_ne!(
            xor.blend_argb(0xFF_11_22_33, 0xFF_44_55_66, 200),
            0xFF_44_55_66
        );
        assert_eq!(xor.effective_src_over_alpha(0xFF_11_22_33), None);

        // ClipRegion operations: unbounded, empty, rect, multi-band rects.
        let empty = ClipRegion::empty();
        assert!(empty.is_empty());
        assert!(!empty.contains(0, 0));
        assert!(empty.clipped_bounds(0, 0, 10, 10, 10, 10).is_none());

        let banded = ClipRegion {
            lox: 0,
            loy: 0,
            hix: 20,
            hiy: 20,
            rects: Some(vec![[0, 0, 5, 5], [10, 10, 15, 15]]),
        };
        assert!(banded.contains(2, 2));
        assert!(!banded.contains(7, 7));
        assert!(banded.contains(12, 12));
        let mut visited = 0usize;
        banded.for_each_clipped_rect(0, 0, 20, 20, |_, _, _, _| {
            visited += 1;
        });
        assert_eq!(visited, 2);
        banded.for_each_clipped_rect(50, 50, 60, 60, |_, _, _, _| {
            visited += 100;
        });
        assert_eq!(visited, 2);
    }

    #[tokio::test]
    async fn test_sg2d_draw_context_and_region_extraction() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        let null_ctx = Sg2dDrawContext::from_sg2d(&Value::Object(None), None)?;
        assert_eq!(null_ctx.color_argb, 0xFF00_0000);

        let bi = vm
            .object(
                "java/awt/image/BufferedImage",
                "III",
                &[8, 8, 2].map(Value::Int),
            )
            .await?;
        let g = vm
            .try_invoke(
                "java/awt/image/BufferedImage",
                "createGraphics()Ljava/awt/Graphics2D;",
                &[bi],
            )
            .await?;
        let ac = vm
            .try_invoke(
                "java/awt/AlphaComposite",
                "getInstance(IF)Ljava/awt/AlphaComposite;",
                &[Value::Int(RULE_SRC_OVER), Value::Float(0.5)],
            )
            .await?;
        vm.invoke(
            "sun/java2d/SunGraphics2D",
            "setComposite(Ljava/awt/Composite;)V",
            &[g.clone(), ac.clone()],
        )
        .await?;
        let ctx = Sg2dDrawContext::from_sg2d(&g, None)?;
        assert!(matches!(ctx.composite, CompositeOp::Alpha { .. }));

        // XOR mode composite extraction.
        let red = vm.class("java/awt/Color").await?.static_value("RED")?;
        vm.invoke(
            "sun/java2d/SunGraphics2D",
            "setXORMode(Ljava/awt/Color;)V",
            &[g.clone(), red],
        )
        .await?;
        let xor_ctx = Sg2dDrawContext::from_sg2d(&g, None)?;
        assert!(matches!(xor_ctx.composite, CompositeOp::Xor { .. }));

        // Multi-band Region extraction.
        let r1 = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYWH(IIII)Lsun/java2d/pipe/Region;",
                &[0, 0, 3, 3].map(Value::Int),
            )
            .await?;
        let r2 = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYWH(IIII)Lsun/java2d/pipe/Region;",
                &[5, 5, 3, 3].map(Value::Int),
            )
            .await?;
        let union = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getUnion(Lsun/java2d/pipe/Region;)Lsun/java2d/pipe/Region;",
                &[r1, r2],
            )
            .await?;
        let clip = ClipRegion::from_region_value(&union)?;
        assert!(clip.rects.is_some());
        assert!(clip.contains(1, 1));
        assert!(!clip.contains(4, 4));
        assert!(clip.contains(6, 6));
        Ok(())
    }
}
