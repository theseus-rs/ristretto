//! Clip regions, Porter-Duff and XOR compositing, and `SunGraphics2D` drawing context extraction.

#![forbid(unsafe_code)]

use ristretto_classloader::Value;
use ristretto_types::Result;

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
                // Fast paths for common opaque full-coverage operations.
                if cov == 255 && (extra_alpha - 1.0).abs() < 1e-6 {
                    match rule {
                        RULE_SRC => return src_argb,
                        RULE_DST => return dst_argb,
                        RULE_CLEAR => return 0,
                        RULE_SRC_OVER if (src_argb >> 24) == 0xFF => return src_argb,
                        RULE_SRC_OVER if (src_argb >> 24) == 0 => return dst_argb,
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

/// Blends `src_argb` onto `bg_argb` using `SRC_OVER` (for `BlitBg`).
#[inline]
#[must_use]
pub(crate) fn blend_over_bg(src_argb: u32, bg_argb: u32) -> u32 {
    porter_duff_blend(RULE_SRC_OVER, 1.0, src_argb, bg_argb, 255)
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

        // eargb already incorporates AlphaComposite.extraAlpha. Blend the original foreground.
        let color_argb = obj
            .value("foregroundColor")
            .ok()
            .filter(|v| !v.is_null())
            .and_then(|v| {
                let c = v.as_object_ref().ok()?;
                c.value("value").ok()
            })
            .and_then(|v| v.as_i32().ok())
            .or_else(|| {
                let v = obj.value("eargb").ok()?;
                v.as_i32().ok()
            })
            .unwrap_or(-16_777_216)
            .cast_unsigned();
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
