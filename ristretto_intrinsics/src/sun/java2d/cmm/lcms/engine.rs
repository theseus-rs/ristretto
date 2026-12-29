//! Pure-Rust ICC v2/v4 color transformation engine.
//!
//! Supports `curv` and `para` (function types 0..=4) forward and inverse tone reproduction
//! curves, RGB Matrix-Shaper profiles, monochrome Gray TRC profiles, `mft1` (LUT8), `mft2`
//! (LUT16 including `grid == 0` as used by `CIEXYZ.pf`), v4 `mAB `/`mBA ` multidimensional
//! LUTs (as used by `PYCC.pf`), D50 `XYZ <-> Lab` (both v2 and v4 encodings), rendering intents
//! `0..=3`, and arbitrary 1..N profile chains.

#![forbid(unsafe_code)]

use crate::sun::java2d::cmm::lcms::format::{MAX_CHANNELS, PixelFormat};
use crate::sun::java2d::cmm::lcms::icc::{
    CLASS_ABSTRACT, CLASS_LINK, CS_GRAY, CS_LAB, CS_RGB, CS_XYZ, IccProfile, TAG_A2B0, TAG_A2B1,
    TAG_A2B2, TAG_B_TRC, TAG_B_XYZ, TAG_B2A0, TAG_B2A1, TAG_B2A2, TAG_G_TRC, TAG_G_XYZ, TAG_K_TRC,
    TAG_R_TRC, TAG_R_XYZ, TAG_WTPT, TYPE_CURV, TYPE_MAB, TYPE_MBA, TYPE_MFT1, TYPE_MFT2, TYPE_PARA,
    color_space_channels, read_s15_fixed16, read_u16_be, read_u32_be,
};

/// ICC PCS D50 illuminant white point.
const D50: [f64; 3] = [0.964_202_88, 1.0, 0.824_905_40];

/// `u1Fixed15Number` scale factor (`65535.0 / 32768.0`, matching `ICC_ColorSpace.ALMOST_TWO`).
const XYZ_SCALE: f64 = 65535.0 / 32768.0;
const INV_XYZ_SCALE: f64 = 32768.0 / 65535.0;

// ==================== Tone Reproduction Curves ====================

#[derive(Clone, Debug)]
enum ToneCurve {
    Identity,
    Gamma(f64),
    Table(Vec<f64>),
    Parametric { func_type: u16, params: [f64; 7] },
}

impl ToneCurve {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let sig = read_u32_be(bytes, 0)?;
        match sig {
            TYPE_CURV => {
                let count = usize::try_from(read_u32_be(bytes, 8)?).ok()?;
                if count == 0 {
                    return Some(Self::Identity);
                }
                if count == 1 {
                    let g_u8_8 = read_u16_be(bytes, 12)?;
                    return Some(Self::Gamma(f64::from(g_u8_8) / 256.0));
                }
                let needed = 12usize.checked_add(count.checked_mul(2)?)?;
                if bytes.len() < needed {
                    return None;
                }
                let mut table = Vec::with_capacity(count);
                for i in 0..count {
                    let v = read_u16_be(bytes, 12 + i * 2)?;
                    table.push(f64::from(v) / 65535.0);
                }
                Some(Self::Table(table))
            }
            TYPE_PARA => {
                let func_type = read_u16_be(bytes, 8)?;
                let param_count = match func_type {
                    0 => 1,
                    1 => 3,
                    2 => 4,
                    3 => 5,
                    4 => 7,
                    _ => return None,
                };
                let needed = 12 + param_count * 4;
                if bytes.len() < needed {
                    return None;
                }
                let mut params = [0.0f64; 7];
                for (i, slot) in params.iter_mut().take(param_count).enumerate() {
                    *slot = read_s15_fixed16(bytes, 12 + i * 4)?;
                }
                Some(Self::Parametric { func_type, params })
            }
            _ => None,
        }
    }

    /// Parse a curve embedded inside an `mAB`/`mBA` curve list and return `(curve, padded_byte_len)`.
    fn parse_with_length(bytes: &[u8]) -> Option<(Self, usize)> {
        let sig = read_u32_be(bytes, 0)?;
        let raw_len = match sig {
            TYPE_CURV => {
                let count = usize::try_from(read_u32_be(bytes, 8)?).ok()?;
                12usize.checked_add(count.checked_mul(2)?)?
            }
            TYPE_PARA => {
                let func_type = read_u16_be(bytes, 8)?;
                let param_count = match func_type {
                    0 => 1,
                    1 => 3,
                    2 => 4,
                    3 => 5,
                    4 => 7,
                    _ => return None,
                };
                12 + param_count * 4
            }
            _ => return None,
        };
        let slice = bytes.get(..raw_len)?;
        let curve = Self::parse(slice)?;
        let aligned = (raw_len + 3) & !3;
        Some((curve, aligned))
    }

    fn eval(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Identity => x,
            Self::Gamma(g) => x.powf(*g),
            Self::Table(table) => eval_1d_table(table, x),
            Self::Parametric { func_type, params } => {
                let [gamma, p_a, p_b, p_c, p_d, p_e, p_f] = *params;
                let y = match func_type {
                    0 => x.powf(gamma),
                    1 => {
                        let threshold = if p_a.abs() > 1e-12 { -p_b / p_a } else { 0.0 };
                        if x >= threshold {
                            f64::mul_add(p_a, x, p_b).max(0.0).powf(gamma)
                        } else {
                            0.0
                        }
                    }
                    2 => {
                        let threshold = if p_a.abs() > 1e-12 { -p_b / p_a } else { 0.0 };
                        if x >= threshold {
                            f64::mul_add(p_a, x, p_b).max(0.0).powf(gamma) + p_c
                        } else {
                            p_c
                        }
                    }
                    3 => {
                        if x >= p_d {
                            f64::mul_add(p_a, x, p_b).max(0.0).powf(gamma)
                        } else {
                            p_c * x
                        }
                    }
                    4 => {
                        if x >= p_d {
                            f64::mul_add(p_a, x, p_b).max(0.0).powf(gamma) + p_e
                        } else {
                            f64::mul_add(p_c, x, p_f)
                        }
                    }
                    _ => x,
                };
                y.clamp(0.0, 1.0)
            }
        }
    }

    /// Invert this curve using analytic inversion when exact, or a precomputed 4096-entry lookup
    /// table inverted via monotonic search.
    fn invert(&self) -> Self {
        match self {
            Self::Identity => Self::Identity,
            Self::Gamma(g) if *g > 1e-12 => Self::Gamma(1.0 / g),
            Self::Parametric {
                func_type: 0,
                params,
            } if params[0] > 1e-12 => Self::Gamma(1.0 / params[0]),
            _ => {
                const N: usize = 4096;
                let mut inv = Vec::with_capacity(N);
                let sample_count = 4096usize;
                let mut fwd = Vec::with_capacity(sample_count);
                for i in 0..sample_count {
                    #[expect(clippy::cast_precision_loss)]
                    let x = i as f64 / (sample_count - 1) as f64;
                    fwd.push(self.eval(x));
                }
                let increasing =
                    fwd.last().copied().unwrap_or(1.0) >= fwd.first().copied().unwrap_or(0.0);
                for i in 0..N {
                    #[expect(clippy::cast_precision_loss)]
                    let target = i as f64 / (N - 1) as f64;
                    let x = invert_sampled(&fwd, target, increasing);
                    inv.push(x);
                }
                Self::Table(inv)
            }
        }
    }
}

fn eval_1d_table(table: &[f64], x: f64) -> f64 {
    if table.is_empty() {
        return x;
    }
    if table.len() == 1 {
        return table.first().copied().unwrap_or(x);
    }
    #[expect(clippy::cast_precision_loss)]
    let scaled = x.clamp(0.0, 1.0) * (table.len() - 1) as f64;
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let lo = (scaled.floor() as usize).min(table.len() - 1);
    let hi = (lo + 1).min(table.len() - 1);
    #[expect(clippy::cast_precision_loss)]
    let frac = scaled - lo as f64;
    let v0 = table.get(lo).copied().unwrap_or(0.0);
    let v1 = table.get(hi).copied().unwrap_or(v0);
    f64::mul_add(v1 - v0, frac, v0)
}

fn invert_sampled(fwd: &[f64], target: f64, increasing: bool) -> f64 {
    let n = fwd.len();
    if n < 2 {
        return target;
    }
    if increasing {
        if target <= fwd.first().copied().unwrap_or(0.0) {
            return 0.0;
        }
        if target >= fwd.last().copied().unwrap_or(1.0) {
            return 1.0;
        }
        let mut lo = 0usize;
        let mut hi = n - 1;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if fwd.get(mid).copied().unwrap_or(0.0) <= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let y0 = fwd.get(lo).copied().unwrap_or(0.0);
        let y1 = fwd.get(hi).copied().unwrap_or(y0);
        let t = if (y1 - y0).abs() > 1e-12 {
            ((target - y0) / (y1 - y0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        #[expect(clippy::cast_precision_loss)]
        {
            (lo as f64 + t) / (n - 1) as f64
        }
    } else {
        if target >= fwd.first().copied().unwrap_or(1.0) {
            return 0.0;
        }
        if target <= fwd.last().copied().unwrap_or(0.0) {
            return 1.0;
        }
        let mut lo = 0usize;
        let mut hi = n - 1;
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if fwd.get(mid).copied().unwrap_or(0.0) >= target {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let y0 = fwd.get(lo).copied().unwrap_or(0.0);
        let y1 = fwd.get(hi).copied().unwrap_or(y0);
        let t = if (y0 - y1).abs() > 1e-12 {
            ((y0 - target) / (y0 - y1)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        #[expect(clippy::cast_precision_loss)]
        {
            (lo as f64 + t) / (n - 1) as f64
        }
    }
}

// ==================== CLUT Interpolation ====================

#[derive(Clone, Debug)]
struct Clut {
    in_channels: usize,
    out_channels: usize,
    grid_points: Vec<usize>,
    strides: Vec<usize>,
    data: Vec<f64>,
}

impl Clut {
    fn new(
        in_channels: usize,
        out_channels: usize,
        grid_points: Vec<usize>,
        data: Vec<f64>,
    ) -> Option<Self> {
        if in_channels == 0 || out_channels == 0 || grid_points.len() != in_channels {
            return None;
        }
        let mut strides = vec![0usize; in_channels];
        let mut stride = out_channels;
        for d in (0..in_channels).rev() {
            let g = *grid_points.get(d)?;
            if g < 2 {
                return None;
            }
            if let Some(slot) = strides.get_mut(d) {
                *slot = stride;
            }
            stride = stride.checked_mul(g)?;
        }
        if data.len() < stride {
            return None;
        }
        Some(Self {
            in_channels,
            out_channels,
            grid_points,
            strides,
            data,
        })
    }

    /// Evaluate N-dimensional multilinear interpolation over `[0..1]^in_channels`.
    fn eval(&self, input: &[f64], output: &mut [f64; MAX_CHANNELS]) {
        if self.in_channels == 3 {
            self.eval_3d(input, output);
            return;
        }
        // General N-D multilinear interpolation (for CMYK 4D, N-channel profiles, etc.)
        let dims = self.in_channels.min(MAX_CHANNELS);
        let mut base_idx = [0usize; MAX_CHANNELS];
        let mut next_idx = [0usize; MAX_CHANNELS];
        let mut fracs = [0.0f64; MAX_CHANNELS];

        for d in 0..dims {
            let g = self.grid_points.get(d).copied().unwrap_or(2);
            #[expect(clippy::cast_precision_loss)]
            let pos = input.get(d).copied().unwrap_or(0.0).clamp(0.0, 1.0) * (g - 1) as f64;
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let lo = (pos.floor() as usize).min(g - 1);
            let hi = (lo + 1).min(g - 1);
            #[expect(clippy::cast_precision_loss)]
            let f = pos - lo as f64;
            if let Some(s) = base_idx.get_mut(d) {
                *s = lo;
            }
            if let Some(s) = next_idx.get_mut(d) {
                *s = hi;
            }
            if let Some(s) = fracs.get_mut(d) {
                *s = f;
            }
        }

        for slot in output.iter_mut().take(self.out_channels) {
            *slot = 0.0;
        }
        let corners = 1usize << dims;
        for mask in 0..corners {
            let mut weight = 1.0f64;
            let mut offset = 0usize;
            for d in 0..dims {
                let stride = self.strides.get(d).copied().unwrap_or(0);
                let f = fracs.get(d).copied().unwrap_or(0.0);
                if (mask & (1usize << d)) != 0 {
                    weight *= f;
                    offset += next_idx.get(d).copied().unwrap_or(0) * stride;
                } else {
                    weight *= 1.0 - f;
                    offset += base_idx.get(d).copied().unwrap_or(0) * stride;
                }
            }
            if weight == 0.0 {
                continue;
            }
            for o in 0..self.out_channels {
                if let (Some(dst), Some(&val)) = (output.get_mut(o), self.data.get(offset + o)) {
                    *dst = f64::mul_add(val, weight, *dst);
                }
            }
        }
    }

    fn eval_3d(&self, input: &[f64], output: &mut [f64; MAX_CHANNELS]) {
        let g0 = self.grid_points.first().copied().unwrap_or(2);
        let g1 = self.grid_points.get(1).copied().unwrap_or(2);
        let g2 = self.grid_points.get(2).copied().unwrap_or(2);
        let s0 = self.strides.first().copied().unwrap_or(0);
        let s1 = self.strides.get(1).copied().unwrap_or(0);
        let s2 = self.strides.get(2).copied().unwrap_or(0);

        #[expect(clippy::cast_precision_loss)]
        let p0 = input.first().copied().unwrap_or(0.0).clamp(0.0, 1.0) * (g0 - 1) as f64;
        #[expect(clippy::cast_precision_loss)]
        let p1 = input.get(1).copied().unwrap_or(0.0).clamp(0.0, 1.0) * (g1 - 1) as f64;
        #[expect(clippy::cast_precision_loss)]
        let p2 = input.get(2).copied().unwrap_or(0.0).clamp(0.0, 1.0) * (g2 - 1) as f64;

        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i0 = (p0.floor() as usize).min(g0 - 1);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i1 = (p1.floor() as usize).min(g1 - 1);
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i2 = (p2.floor() as usize).min(g2 - 1);

        let j0 = (i0 + 1).min(g0 - 1);
        let j1 = (i1 + 1).min(g1 - 1);
        let j2 = (i2 + 1).min(g2 - 1);

        #[expect(clippy::cast_precision_loss)]
        let f0 = p0 - i0 as f64;
        #[expect(clippy::cast_precision_loss)]
        let f1 = p1 - i1 as f64;
        #[expect(clippy::cast_precision_loss)]
        let f2 = p2 - i2 as f64;

        let idx000 = i0 * s0 + i1 * s1 + i2 * s2;
        let idx001 = i0 * s0 + i1 * s1 + j2 * s2;
        let idx010 = i0 * s0 + j1 * s1 + i2 * s2;
        let idx011 = i0 * s0 + j1 * s1 + j2 * s2;
        let idx100 = j0 * s0 + i1 * s1 + i2 * s2;
        let idx101 = j0 * s0 + i1 * s1 + j2 * s2;
        let idx110 = j0 * s0 + j1 * s1 + i2 * s2;
        let idx111 = j0 * s0 + j1 * s1 + j2 * s2;

        for o in 0..self.out_channels {
            let c000 = self.data.get(idx000 + o).copied().unwrap_or(0.0);
            let c001 = self.data.get(idx001 + o).copied().unwrap_or(0.0);
            let c010 = self.data.get(idx010 + o).copied().unwrap_or(0.0);
            let c011 = self.data.get(idx011 + o).copied().unwrap_or(0.0);
            let c100 = self.data.get(idx100 + o).copied().unwrap_or(0.0);
            let c101 = self.data.get(idx101 + o).copied().unwrap_or(0.0);
            let c110 = self.data.get(idx110 + o).copied().unwrap_or(0.0);
            let c111 = self.data.get(idx111 + o).copied().unwrap_or(0.0);

            let interp_00 = f64::mul_add(c001 - c000, f2, c000);
            let interp_01 = f64::mul_add(c011 - c010, f2, c010);
            let interp_10 = f64::mul_add(c101 - c100, f2, c100);
            let interp_11 = f64::mul_add(c111 - c110, f2, c110);
            let plane_lo = (interp_01 - interp_00).mul_add(f1, interp_00);
            let plane_hi = (interp_11 - interp_10).mul_add(f1, interp_10);
            if let Some(dst) = output.get_mut(o) {
                *dst = (plane_hi - plane_lo).mul_add(f0, plane_lo);
            }
        }
    }
}

// ==================== Pipeline Stages ====================

#[derive(Clone, Debug)]
enum Stage {
    Curves(Vec<ToneCurve>),
    Matrix3x3 {
        mat: [[f64; 3]; 3],
        offset: [f64; 3],
        clamp_output: bool,
    },
    Clut(Clut),
    GrayToXyzD50,
    XyzD50ToGray,
    Scale3([f64; 3]),
    /// Physical D50 XYZ -> physical Lab (`[L*, a*, b*]`).
    XyzToLab,
    /// Physical Lab (`[L*, a*, b*]`) -> physical D50 XYZ.
    LabToXyz,
    /// Normalized u1Fixed15 `[0..1]` -> physical XYZ (`* 65535/32768`).
    NormToPhysXyz,
    /// Physical XYZ -> normalized u1Fixed15 `[0..1]` (`* 32768/65535`).
    PhysToNormXyz,
    /// Normalized v4 Lab `[0..1]` -> physical Lab (`L=v*100`, `a,b=v*255-128`).
    NormV4ToPhysLab,
    /// Physical Lab -> normalized v4 Lab `[0..1]`.
    PhysToNormV4Lab,
    /// Normalized v2 16-bit Lab (`mft2`) -> physical Lab.
    NormV2ToPhysLab,
    /// Physical Lab -> normalized v2 16-bit Lab (`mft2`).
    PhysToNormV2Lab,
}

impl Stage {
    fn apply(&self, v: &mut [f64; MAX_CHANNELS]) {
        match self {
            Self::Curves(curves) => {
                for (i, curve) in curves.iter().enumerate() {
                    if let Some(slot) = v.get_mut(i) {
                        *slot = curve.eval(*slot);
                    }
                }
            }
            Self::Matrix3x3 {
                mat,
                offset,
                clamp_output,
            } => {
                let x = v[0];
                let y = v[1];
                let z = v[2];
                let mut r0 = f64::mul_add(mat[0][2], z, f64::mul_add(mat[0][1], y, mat[0][0] * x))
                    + offset[0];
                let mut r1 = f64::mul_add(mat[1][2], z, f64::mul_add(mat[1][1], y, mat[1][0] * x))
                    + offset[1];
                let mut r2 = f64::mul_add(mat[2][2], z, f64::mul_add(mat[2][1], y, mat[2][0] * x))
                    + offset[2];
                if *clamp_output {
                    r0 = r0.clamp(0.0, 1.0);
                    r1 = r1.clamp(0.0, 1.0);
                    r2 = r2.clamp(0.0, 1.0);
                }
                v[0] = r0;
                v[1] = r1;
                v[2] = r2;
            }
            Self::Clut(clut) => {
                let mut tmp = [0.0f64; MAX_CHANNELS];
                clut.eval(v, &mut tmp);
                *v = tmp;
            }
            Self::GrayToXyzD50 => {
                let y = v[0].clamp(0.0, 1.0);
                v[0] = y * D50[0];
                v[1] = y * D50[1];
                v[2] = y * D50[2];
            }
            Self::XyzD50ToGray => {
                v[0] = v[1].clamp(0.0, 1.0);
            }
            Self::Scale3(scale) => {
                v[0] *= scale[0];
                v[1] *= scale[1];
                v[2] *= scale[2];
            }
            Self::XyzToLab => {
                let [l, a, b] = xyz_to_lab([v[0], v[1], v[2]]);
                v[0] = l;
                v[1] = a;
                v[2] = b;
            }
            Self::LabToXyz => {
                let [x, y, z] = lab_to_xyz([v[0], v[1], v[2]]);
                v[0] = x;
                v[1] = y;
                v[2] = z;
            }
            Self::NormToPhysXyz => {
                v[0] *= XYZ_SCALE;
                v[1] *= XYZ_SCALE;
                v[2] *= XYZ_SCALE;
            }
            Self::PhysToNormXyz => {
                v[0] = (v[0] * INV_XYZ_SCALE).clamp(0.0, 1.0);
                v[1] = (v[1] * INV_XYZ_SCALE).clamp(0.0, 1.0);
                v[2] = (v[2] * INV_XYZ_SCALE).clamp(0.0, 1.0);
            }
            Self::NormV4ToPhysLab => {
                v[0] *= 100.0;
                v[1] = v[1].mul_add(255.0, -128.0);
                v[2] = v[2].mul_add(255.0, -128.0);
            }
            Self::PhysToNormV4Lab => {
                v[0] = (v[0] / 100.0).clamp(0.0, 1.0);
                v[1] = ((v[1] + 128.0) / 255.0).clamp(0.0, 1.0);
                v[2] = ((v[2] + 128.0) / 255.0).clamp(0.0, 1.0);
            }
            Self::NormV2ToPhysLab => {
                v[0] = v[0] * (65535.0 / 65280.0) * 100.0;
                v[1] = v[1].mul_add(65535.0 / 256.0, -128.0);
                v[2] = v[2].mul_add(65535.0 / 256.0, -128.0);
            }
            Self::PhysToNormV2Lab => {
                v[0] = ((v[0] / 100.0) * (65280.0 / 65535.0)).clamp(0.0, 1.0);
                v[1] = ((v[1] + 128.0) * (256.0 / 65535.0)).clamp(0.0, 1.0);
                v[2] = ((v[2] + 128.0) * (256.0 / 65535.0)).clamp(0.0, 1.0);
            }
        }
    }
}

fn xyz_to_lab(xyz: [f64; 3]) -> [f64; 3] {
    const EPSILON: f64 = 216.0 / 24389.0;
    const KAPPA: f64 = 24389.0 / 27.0;
    let f = |t: f64| {
        if t > EPSILON {
            t.cbrt()
        } else {
            KAPPA.mul_add(t, 16.0) / 116.0
        }
    };
    let fx = f((xyz[0] / D50[0]).max(0.0));
    let fy = f((xyz[1] / D50[1]).max(0.0));
    let fz = f((xyz[2] / D50[2]).max(0.0));
    [
        116.0f64.mul_add(fy, -16.0),
        500.0 * (fx - fy),
        200.0 * (fy - fz),
    ]
}

fn lab_to_xyz(lab: [f64; 3]) -> [f64; 3] {
    const DELTA: f64 = 6.0 / 29.0;
    let finv = |t: f64| {
        if t > DELTA {
            t * t * t
        } else {
            (108.0 / 841.0) * (t - 4.0 / 29.0)
        }
    };
    let fy = (lab[0] + 16.0) / 116.0;
    let fx = fy + lab[1] / 500.0;
    let fz = fy - lab[2] / 200.0;
    [finv(fx) * D50[0], finv(fy) * D50[1], finv(fz) * D50[2]]
}

fn invert_3x3(m: [[f64; 3]; 3]) -> Option<[[f64; 3]; 3]> {
    let c00 = m[1][2].mul_add(-m[2][1], m[1][1] * m[2][2]);
    let c01 = -m[1][2].mul_add(-m[2][0], m[1][0] * m[2][2]);
    let c02 = m[1][1].mul_add(-m[2][0], m[1][0] * m[2][1]);
    let det = m[0][2].mul_add(c02, m[0][1].mul_add(c01, m[0][0] * c00));
    if det.abs() < 1e-15 {
        return None;
    }
    let inv_det = 1.0 / det;
    let c10 = -m[0][2].mul_add(-m[2][1], m[0][1] * m[2][2]);
    let c11 = m[0][2].mul_add(-m[2][0], m[0][0] * m[2][2]);
    let c12 = -m[0][1].mul_add(-m[2][0], m[0][0] * m[2][1]);
    let c20 = m[0][2].mul_add(-m[1][1], m[0][1] * m[1][2]);
    let c21 = -m[0][2].mul_add(-m[1][0], m[0][0] * m[1][2]);
    let c22 = m[0][1].mul_add(-m[1][0], m[0][0] * m[1][1]);
    Some([
        [c00 * inv_det, c10 * inv_det, c20 * inv_det],
        [c01 * inv_det, c11 * inv_det, c21 * inv_det],
        [c02 * inv_det, c12 * inv_det, c22 * inv_det],
    ])
}

// ==================== Tag Parsers (mft1, mft2, mAB, mBA) ====================

#[derive(Clone, Copy, Eq, PartialEq)]
enum LutKind {
    Mft1,
    Mft2,
    Mab,
    Mba,
}

#[expect(clippy::too_many_lines)]
fn parse_mft1_or_mft2(
    bytes: &[u8],
    input_is_xyz: bool,
    stages: &mut Vec<Stage>,
) -> Option<LutKind> {
    let sig = read_u32_be(bytes, 0)?;
    let is_16 = match sig {
        TYPE_MFT1 => false,
        TYPE_MFT2 => true,
        _ => return None,
    };
    let in_ch = usize::from(*bytes.get(8)?);
    let out_ch = usize::from(*bytes.get(9)?);
    let grid = usize::from(*bytes.get(10)?);
    if in_ch == 0 || out_ch == 0 || in_ch > MAX_CHANNELS || out_ch > MAX_CHANNELS {
        return None;
    }

    let mut mat = [[0.0f64; 3]; 3];
    for (r, row) in mat.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = read_s15_fixed16(bytes, 12 + (r * 3 + c) * 4)?;
        }
    }

    let (in_entries, out_entries, mut pos) = if is_16 {
        let ie = usize::from(read_u16_be(bytes, 48)?);
        let oe = usize::from(read_u16_be(bytes, 50)?);
        (ie, oe, 52usize)
    } else {
        (256usize, 256usize, 48usize)
    };
    if in_entries < 2 || out_entries < 2 {
        return None;
    }

    // 1. Matrix (only applied when input space is XYZ and in_ch == 3)
    if input_is_xyz && in_ch == 3 && !is_identity_matrix(&mat) {
        stages.push(Stage::Matrix3x3 {
            mat,
            offset: [0.0; 3],
            clamp_output: true,
        });
    }

    // 2. Input 1D LUTs
    let mut in_curves = Vec::with_capacity(in_ch);
    for _ in 0..in_ch {
        let mut tbl = Vec::with_capacity(in_entries);
        for _ in 0..in_entries {
            let val = if is_16 {
                let u = read_u16_be(bytes, pos)?;
                pos += 2;
                f64::from(u) / 65535.0
            } else {
                let b = *bytes.get(pos)?;
                pos += 1;
                f64::from(b) / 255.0
            };
            tbl.push(val);
        }
        in_curves.push(ToneCurve::Table(tbl));
    }
    stages.push(Stage::Curves(in_curves));

    // 3. CLUT (note: grid == 0 is valid and means pass-through, e.g. OpenJDK CIEXYZ.pf!)
    if grid >= 2 {
        let mut total_points = 1usize;
        for _ in 0..in_ch {
            total_points = total_points.checked_mul(grid)?;
        }
        let total_samples = total_points.checked_mul(out_ch)?;
        let mut data = Vec::with_capacity(total_samples);
        for _ in 0..total_samples {
            let val = if is_16 {
                let u = read_u16_be(bytes, pos)?;
                pos += 2;
                f64::from(u) / 65535.0
            } else {
                let b = *bytes.get(pos)?;
                pos += 1;
                f64::from(b) / 255.0
            };
            data.push(val);
        }
        let clut = Clut::new(in_ch, out_ch, vec![grid; in_ch], data)?;
        stages.push(Stage::Clut(clut));
    } else if grid == 1 {
        let mut data = Vec::with_capacity(out_ch);
        for _ in 0..out_ch {
            let val = if is_16 {
                let u = read_u16_be(bytes, pos)?;
                pos += 2;
                f64::from(u) / 65535.0
            } else {
                let b = *bytes.get(pos)?;
                pos += 1;
                f64::from(b) / 255.0
            };
            data.push(val);
        }
        let _ = data;
    } else if in_ch != out_ch {
        return None;
    }

    // 4. Output 1D LUTs
    let mut out_curves = Vec::with_capacity(out_ch);
    for _ in 0..out_ch {
        let mut tbl = Vec::with_capacity(out_entries);
        for _ in 0..out_entries {
            let val = if is_16 {
                let u = read_u16_be(bytes, pos)?;
                pos += 2;
                f64::from(u) / 65535.0
            } else {
                let b = *bytes.get(pos)?;
                pos += 1;
                f64::from(b) / 255.0
            };
            tbl.push(val);
        }
        out_curves.push(ToneCurve::Table(tbl));
    }
    stages.push(Stage::Curves(out_curves));

    Some(if is_16 { LutKind::Mft2 } else { LutKind::Mft1 })
}

fn parse_curve_list(bytes: &[u8], offset: usize, count: usize) -> Option<Vec<ToneCurve>> {
    let mut curves = Vec::with_capacity(count);
    let mut pos = offset;
    for _ in 0..count {
        let slice = bytes.get(pos..)?;
        let (curve, padded_len) = ToneCurve::parse_with_length(slice)?;
        curves.push(curve);
        pos = pos.checked_add(padded_len)?;
    }
    Some(curves)
}

fn parse_mab_matrix(bytes: &[u8], offset: usize) -> Option<Stage> {
    let mut mat = [[0.0f64; 3]; 3];
    for (r, row) in mat.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = read_s15_fixed16(bytes, offset + (r * 3 + c) * 4)?;
        }
    }
    let off = [
        read_s15_fixed16(bytes, offset + 36)?,
        read_s15_fixed16(bytes, offset + 40)?,
        read_s15_fixed16(bytes, offset + 44)?,
    ];
    Some(Stage::Matrix3x3 {
        mat,
        offset: off,
        clamp_output: true,
    })
}

fn parse_mab_clut(bytes: &[u8], offset: usize, in_ch: usize, out_ch: usize) -> Option<Clut> {
    let mut grid_points = Vec::with_capacity(in_ch);
    let mut total_points = 1usize;
    for i in 0..in_ch {
        let g = usize::from(*bytes.get(offset + i)?);
        if g < 2 {
            return None;
        }
        total_points = total_points.checked_mul(g)?;
        grid_points.push(g);
    }
    let precision = *bytes.get(offset + 16)?;
    let total_samples = total_points.checked_mul(out_ch)?;
    let mut pos = offset + 20;
    let mut data = Vec::with_capacity(total_samples);
    match precision {
        1 => {
            for _ in 0..total_samples {
                data.push(f64::from(*bytes.get(pos)?) / 255.0);
                pos += 1;
            }
        }
        2 => {
            for _ in 0..total_samples {
                data.push(f64::from(read_u16_be(bytes, pos)?) / 65535.0);
                pos += 2;
            }
        }
        _ => return None,
    }
    Clut::new(in_ch, out_ch, grid_points, data)
}

fn parse_mab_or_mba(bytes: &[u8], stages: &mut Vec<Stage>) -> Option<LutKind> {
    let sig = read_u32_be(bytes, 0)?;
    let is_a_to_b = match sig {
        TYPE_MAB => true,
        TYPE_MBA => false,
        _ => return None,
    };
    let in_ch = usize::from(*bytes.get(8)?);
    let out_ch = usize::from(*bytes.get(9)?);
    if in_ch == 0 || out_ch == 0 || in_ch > MAX_CHANNELS || out_ch > MAX_CHANNELS {
        return None;
    }
    let b_off = usize::try_from(read_u32_be(bytes, 12)?).ok()?;
    let mat_off = usize::try_from(read_u32_be(bytes, 16)?).ok()?;
    let m_off = usize::try_from(read_u32_be(bytes, 20)?).ok()?;
    let clut_off = usize::try_from(read_u32_be(bytes, 24)?).ok()?;
    let a_off = usize::try_from(read_u32_be(bytes, 28)?).ok()?;

    if is_a_to_b {
        // mAB: A curves (in_ch) -> CLUT (in_ch -> out_ch) -> M curves (out_ch) -> Matrix -> B curves (out_ch)
        if a_off != 0 {
            stages.push(Stage::Curves(parse_curve_list(bytes, a_off, in_ch)?));
        }
        if clut_off != 0 {
            stages.push(Stage::Clut(parse_mab_clut(bytes, clut_off, in_ch, out_ch)?));
        }
        if m_off != 0 {
            stages.push(Stage::Curves(parse_curve_list(bytes, m_off, out_ch)?));
        }
        if mat_off != 0 {
            stages.push(parse_mab_matrix(bytes, mat_off)?);
        }
        if b_off != 0 {
            stages.push(Stage::Curves(parse_curve_list(bytes, b_off, out_ch)?));
        }
        Some(LutKind::Mab)
    } else {
        // mBA: B curves (in_ch) -> Matrix -> M curves (in_ch) -> CLUT (in_ch -> out_ch) -> A curves (out_ch)
        if b_off != 0 {
            stages.push(Stage::Curves(parse_curve_list(bytes, b_off, in_ch)?));
        }
        if mat_off != 0 {
            stages.push(parse_mab_matrix(bytes, mat_off)?);
        }
        if m_off != 0 {
            stages.push(Stage::Curves(parse_curve_list(bytes, m_off, in_ch)?));
        }
        if clut_off != 0 {
            stages.push(Stage::Clut(parse_mab_clut(bytes, clut_off, in_ch, out_ch)?));
        }
        if a_off != 0 {
            stages.push(Stage::Curves(parse_curve_list(bytes, a_off, out_ch)?));
        }
        Some(LutKind::Mba)
    }
}

fn is_identity_matrix(m: &[[f64; 3]; 3]) -> bool {
    const EPS: f64 = 1e-6;
    (m[0][0] - 1.0).abs() < EPS
        && m[0][1].abs() < EPS
        && m[0][2].abs() < EPS
        && m[1][0].abs() < EPS
        && (m[1][1] - 1.0).abs() < EPS
        && m[1][2].abs() < EPS
        && m[2][0].abs() < EPS
        && m[2][1].abs() < EPS
        && (m[2][2] - 1.0).abs() < EPS
}

// ==================== Profile Stage Compilation ====================

fn select_lut_tag(profile: &IccProfile, intent: i32, a_to_b: bool) -> Option<&[u8]> {
    let order = match (a_to_b, intent) {
        (true, 1 | 3) => [TAG_A2B1, TAG_A2B0, TAG_A2B2],
        (true, 2) => [TAG_A2B2, TAG_A2B0, TAG_A2B1],
        (true, _) => [TAG_A2B0, TAG_A2B1, TAG_A2B2],
        (false, 1 | 3) => [TAG_B2A1, TAG_B2A0, TAG_B2A2],
        (false, 2) => [TAG_B2A2, TAG_B2A0, TAG_B2A1],
        (false, _) => [TAG_B2A0, TAG_B2A1, TAG_B2A2],
    };
    for sig in order {
        if let Some(tag) = profile.find_tag(sig) {
            return Some(tag);
        }
    }
    None
}

/// Append stages converting `profile`'s input space to physical PCS (`XYZ` or `Lab`), or for
/// `CLASS_LINK` converting Device -> Output Device directly.
fn append_device_to_pcs(
    profile: &IccProfile,
    intent: i32,
    input_is_physical_pcs: bool,
    stages: &mut Vec<Stage>,
) -> Result<u32, &'static str> {
    let cs = profile.color_space();
    let pcs = profile.pcs();
    let is_link = profile.device_class() == CLASS_LINK;

    if let Some(tag) = select_lut_tag(profile, intent, true) {
        let sig = read_u32_be(tag, 0).ok_or("Truncated A2B tag")?;
        if input_is_physical_pcs {
            if cs == CS_XYZ {
                stages.push(Stage::PhysToNormXyz);
            } else if cs == CS_LAB {
                if sig == TYPE_MFT2 {
                    stages.push(Stage::PhysToNormV2Lab);
                } else {
                    stages.push(Stage::PhysToNormV4Lab);
                }
            }
        }
        let kind = match sig {
            TYPE_MFT1 | TYPE_MFT2 => {
                parse_mft1_or_mft2(tag, cs == CS_XYZ, stages).ok_or("Invalid mft1/mft2 A2B tag")?
            }
            TYPE_MAB => parse_mab_or_mba(tag, stages).ok_or("Invalid mAB tag")?,
            _ => return Err("Unsupported A2B tag type"),
        };
        if !is_link {
            if pcs == CS_XYZ {
                stages.push(Stage::NormToPhysXyz);
            } else if pcs == CS_LAB {
                if kind == LutKind::Mft2 {
                    stages.push(Stage::NormV2ToPhysLab);
                } else {
                    stages.push(Stage::NormV4ToPhysLab);
                }
            }
        }
        return Ok(pcs);
    }

    // Matrix-shaper fallback (RGB -> physical XYZ)
    if cs == CS_RGB
        && let (Some(r_xyz), Some(g_xyz), Some(b_xyz)) = (
            profile.read_xyz_tag(TAG_R_XYZ),
            profile.read_xyz_tag(TAG_G_XYZ),
            profile.read_xyz_tag(TAG_B_XYZ),
        )
    {
        let r_trc = profile
            .find_tag(TAG_R_TRC)
            .and_then(ToneCurve::parse)
            .ok_or("Missing or invalid rTRC")?;
        let g_trc = profile
            .find_tag(TAG_G_TRC)
            .and_then(ToneCurve::parse)
            .ok_or("Missing or invalid gTRC")?;
        let b_trc = profile
            .find_tag(TAG_B_TRC)
            .and_then(ToneCurve::parse)
            .ok_or("Missing or invalid bTRC")?;
        stages.push(Stage::Curves(vec![r_trc, g_trc, b_trc]));
        stages.push(Stage::Matrix3x3 {
            mat: [
                [r_xyz[0], g_xyz[0], b_xyz[0]],
                [r_xyz[1], g_xyz[1], b_xyz[1]],
                [r_xyz[2], g_xyz[2], b_xyz[2]],
            ],
            offset: [0.0; 3],
            clamp_output: false,
        });
        if pcs == CS_LAB {
            stages.push(Stage::XyzToLab);
        }
        return Ok(pcs);
    }

    // Monochrome Gray TRC fallback (GRAY -> physical XYZ D50)
    if cs == CS_GRAY
        && let Some(k_trc) = profile.find_tag(TAG_K_TRC).and_then(ToneCurve::parse)
    {
        stages.push(Stage::Curves(vec![k_trc]));
        stages.push(Stage::GrayToXyzD50);
        if pcs == CS_LAB {
            stages.push(Stage::XyzToLab);
        }
        return Ok(pcs);
    }

    // Identity XYZ/Lab abstract/colorspace profile with no LUT
    if cs == CS_XYZ && pcs == CS_XYZ {
        if !input_is_physical_pcs {
            stages.push(Stage::NormToPhysXyz);
        }
        return Ok(CS_XYZ);
    }
    if cs == CS_LAB && pcs == CS_LAB {
        if !input_is_physical_pcs {
            stages.push(Stage::NormV4ToPhysLab);
        }
        return Ok(CS_LAB);
    }

    Err("Profile has neither A2B LUT nor valid Matrix-Shaper/Gray TRC")
}

/// Append stages converting physical PCS (`current_pcs`: `XYZ` or `Lab`) to `profile`'s Device space.
fn append_pcs_to_device(
    profile: &IccProfile,
    intent: i32,
    current_pcs: u32,
    stages: &mut Vec<Stage>,
) -> Result<u32, &'static str> {
    let cs = profile.color_space();
    let pcs = profile.pcs();

    // Connect PCS encodings if needed
    connect_pcs(current_pcs, pcs, stages);

    if let Some(tag) = select_lut_tag(profile, intent, false) {
        let sig = read_u32_be(tag, 0).ok_or("Truncated B2A tag")?;
        if pcs == CS_XYZ {
            stages.push(Stage::PhysToNormXyz);
        } else if pcs == CS_LAB {
            if sig == TYPE_MFT2 {
                stages.push(Stage::PhysToNormV2Lab);
            } else {
                stages.push(Stage::PhysToNormV4Lab);
            }
        }
        match sig {
            TYPE_MFT1 | TYPE_MFT2 => {
                parse_mft1_or_mft2(tag, pcs == CS_XYZ, stages)
                    .ok_or("Invalid mft1/mft2 B2A tag")?;
            }
            TYPE_MBA => {
                parse_mab_or_mba(tag, stages).ok_or("Invalid mBA tag")?;
            }
            _ => return Err("Unsupported B2A tag type"),
        }
        return Ok(cs);
    }

    // Matrix-shaper inverse fallback (physical XYZ -> RGB)
    if cs == CS_RGB
        && let (Some(r_xyz), Some(g_xyz), Some(b_xyz)) = (
            profile.read_xyz_tag(TAG_R_XYZ),
            profile.read_xyz_tag(TAG_G_XYZ),
            profile.read_xyz_tag(TAG_B_XYZ),
        )
    {
        if pcs == CS_LAB {
            stages.push(Stage::LabToXyz);
        }
        let mat = [
            [r_xyz[0], g_xyz[0], b_xyz[0]],
            [r_xyz[1], g_xyz[1], b_xyz[1]],
            [r_xyz[2], g_xyz[2], b_xyz[2]],
        ];
        let inv = invert_3x3(mat).ok_or("Singular RGB colorant matrix")?;
        let r_inv = profile
            .find_tag(TAG_R_TRC)
            .and_then(ToneCurve::parse)
            .ok_or("Missing or invalid rTRC")?
            .invert();
        let g_inv = profile
            .find_tag(TAG_G_TRC)
            .and_then(ToneCurve::parse)
            .ok_or("Missing or invalid gTRC")?
            .invert();
        let b_inv = profile
            .find_tag(TAG_B_TRC)
            .and_then(ToneCurve::parse)
            .ok_or("Missing or invalid bTRC")?
            .invert();
        stages.push(Stage::Matrix3x3 {
            mat: inv,
            offset: [0.0; 3],
            clamp_output: true,
        });
        stages.push(Stage::Curves(vec![r_inv, g_inv, b_inv]));
        return Ok(CS_RGB);
    }

    // Monochrome Gray TRC inverse fallback (physical XYZ -> GRAY)
    if cs == CS_GRAY
        && let Some(k_inv) = profile
            .find_tag(TAG_K_TRC)
            .and_then(ToneCurve::parse)
            .map(|c| c.invert())
    {
        if pcs == CS_LAB {
            stages.push(Stage::LabToXyz);
        }
        stages.push(Stage::XyzD50ToGray);
        stages.push(Stage::Curves(vec![k_inv]));
        return Ok(CS_GRAY);
    }

    // Identity XYZ/Lab
    if cs == CS_XYZ {
        if pcs == CS_LAB {
            stages.push(Stage::LabToXyz);
        }
        stages.push(Stage::PhysToNormXyz);
        return Ok(CS_XYZ);
    }
    if cs == CS_LAB {
        if pcs == CS_XYZ {
            stages.push(Stage::XyzToLab);
        }
        stages.push(Stage::PhysToNormV4Lab);
        return Ok(CS_LAB);
    }

    Err("Profile has neither B2A LUT nor valid Matrix-Shaper/Gray TRC")
}

fn connect_pcs(from_pcs: u32, to_pcs: u32, stages: &mut Vec<Stage>) {
    if from_pcs == CS_XYZ && to_pcs == CS_LAB {
        stages.push(Stage::XyzToLab);
    } else if from_pcs == CS_LAB && to_pcs == CS_XYZ {
        stages.push(Stage::LabToXyz);
    }
}

fn apply_absolute_colorimetric(
    src_profile: &IccProfile,
    dst_profile: &IccProfile,
    current_pcs: u32,
    stages: &mut Vec<Stage>,
) -> u32 {
    let src_wp = src_profile.read_xyz_tag(TAG_WTPT).unwrap_or(D50);
    let dst_wp = dst_profile.read_xyz_tag(TAG_WTPT).unwrap_or(D50);
    if dst_wp[0].abs() < 1e-9 || dst_wp[1].abs() < 1e-9 || dst_wp[2].abs() < 1e-9 {
        return current_pcs;
    }
    let scale = [
        src_wp[0] / dst_wp[0],
        src_wp[1] / dst_wp[1],
        src_wp[2] / dst_wp[2],
    ];
    if (scale[0] - 1.0).abs() < 1e-6
        && (scale[1] - 1.0).abs() < 1e-6
        && (scale[2] - 1.0).abs() < 1e-6
    {
        return current_pcs;
    }
    if current_pcs == CS_LAB {
        stages.push(Stage::LabToXyz);
    }
    stages.push(Stage::Scale3(scale));
    CS_XYZ
}

// ==================== Compiled Color Transform ====================

/// Compiled multi-profile ICC color transform ready for concurrent scanline conversion.
#[derive(Debug)]
pub(crate) struct ColorTransform {
    pub(crate) in_format: PixelFormat,
    pub(crate) out_format: PixelFormat,
    stages: Vec<Stage>,
}

impl ColorTransform {
    /// Compile a 1..N ICC profile chain for the given rendering intent and pixel formats.
    #[expect(clippy::too_many_lines)]
    pub(crate) fn compile(
        profiles: &[IccProfile],
        rendering_intent: i32,
        in_format: PixelFormat,
        out_format: PixelFormat,
    ) -> Result<Self, &'static str> {
        let first = profiles.first().ok_or("Empty profile list")?;
        let last = profiles.last().ok_or("Empty profile list")?;

        let expected_in_ch = first.input_channels();
        let expected_out_ch = last.output_channels();
        if in_format.channels == 0 || in_format.channels != expected_in_ch {
            return Err("Input pixel format channel count mismatches source profile");
        }
        if out_format.channels == 0 || out_format.channels != expected_out_ch {
            return Err("Output pixel format channel count mismatches destination profile");
        }
        if !in_format.matches_icc_colorspace(first.color_space()) {
            return Err("Input pixel format color space mismatches source profile");
        }
        let last_out_cs = if last.device_class() == CLASS_LINK {
            last.pcs()
        } else {
            last.color_space()
        };
        if !out_format.matches_icc_colorspace(last_out_cs) {
            return Err("Output pixel format color space mismatches destination profile");
        }

        let intent = if rendering_intent == -1 {
            // OpenJDK `ColorTransform.Any` (-1) -> Perceptual (0)
            0
        } else {
            rendering_intent
        };

        let mut stages = Vec::new();

        if profiles.len() == 1 {
            let class = first.device_class();
            if class == CLASS_LINK {
                let _ = append_device_to_pcs(first, intent, false, &mut stages)?;
            } else if class == CLASS_ABSTRACT {
                let out_pcs = append_device_to_pcs(first, intent, false, &mut stages)?;
                if out_pcs == CS_XYZ {
                    stages.push(Stage::PhysToNormXyz);
                } else if out_pcs == CS_LAB {
                    stages.push(Stage::PhysToNormV4Lab);
                }
            } else {
                // Single non-link profile with matching input/output space: identity
                let _ = color_space_channels(first.color_space());
            }
            return Ok(Self {
                in_format,
                out_format,
                stages,
            });
        }

        // Multi-profile chain (n >= 2)
        let mut current_space = append_device_to_pcs(first, intent, false, &mut stages)?;
        let mut in_pcs = first.device_class() != CLASS_LINK;
        let mut prev_profile = first;

        for profile in profiles.iter().skip(1).take(profiles.len() - 2) {
            let class = profile.device_class();
            if class == CLASS_ABSTRACT {
                if !in_pcs {
                    return Err("Abstract profile must follow a PCS space");
                }
                connect_pcs(current_space, profile.color_space(), &mut stages);
                current_space = append_device_to_pcs(profile, intent, true, &mut stages)?;
                in_pcs = true;
            } else if class == CLASS_LINK {
                if in_pcs {
                    // Convert PCS to device if link expects PCS as input
                    let input_is_phys =
                        profile.color_space() == CS_XYZ || profile.color_space() == CS_LAB;
                    if input_is_phys {
                        connect_pcs(current_space, profile.color_space(), &mut stages);
                    }
                    current_space =
                        append_device_to_pcs(profile, intent, input_is_phys, &mut stages)?;
                } else {
                    current_space = append_device_to_pcs(profile, intent, false, &mut stages)?;
                }
                in_pcs = false;
            } else {
                // Intermediate device/colorspace profile (e.g. proofing or intermediate color space)
                if in_pcs {
                    let _ = append_pcs_to_device(profile, intent, current_space, &mut stages)?;
                }
                current_space = append_device_to_pcs(profile, intent, false, &mut stages)?;
                in_pcs = true;
            }
            prev_profile = profile;
        }

        // Final profile
        if last.device_class() == CLASS_LINK {
            let input_is_phys =
                in_pcs && (last.color_space() == CS_XYZ || last.color_space() == CS_LAB);
            if input_is_phys {
                connect_pcs(current_space, last.color_space(), &mut stages);
            }
            let _ = append_device_to_pcs(last, intent, input_is_phys, &mut stages)?;
        } else if last.device_class() == CLASS_ABSTRACT {
            if in_pcs {
                connect_pcs(current_space, last.color_space(), &mut stages);
            }
            let out_pcs = append_device_to_pcs(last, intent, in_pcs, &mut stages)?;
            if out_pcs == CS_XYZ {
                stages.push(Stage::PhysToNormXyz);
            } else if out_pcs == CS_LAB {
                stages.push(Stage::PhysToNormV4Lab);
            }
        } else {
            if intent == 3 && in_pcs {
                current_space =
                    apply_absolute_colorimetric(prev_profile, last, current_space, &mut stages);
            }
            let _ = append_pcs_to_device(last, intent, current_space, &mut stages)?;
        }

        Ok(Self {
            in_format,
            out_format,
            stages,
        })
    }

    /// Transform a single scanline (`width` pixels) from `src_row` bytes into `dst_row` bytes.
    pub(crate) fn transform_row(&self, src_row: &[u8], dst_row: &mut [u8], width: usize) {
        let copy_extra = if self.in_format.extra > 0 && self.out_format.extra > 0 {
            self.in_format.extra.min(self.out_format.extra)
        } else {
            0
        };

        let mut color = [0.0f64; MAX_CHANNELS];
        let mut extra = [1.0f64; 8];

        for x in 0..width {
            self.in_format
                .unpack_pixel(src_row, x, width, &mut color, &mut extra);
            for stage in &self.stages {
                stage.apply(&mut color);
            }
            self.out_format
                .pack_pixel(&color, &extra, copy_extra, dst_row, x, width);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_near(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn parametric_curves_decode_the_piecewise_icc_equations() {
        // All coefficients below are exact signed 15.16 fixed-point numbers. Each pair of
        // expected outputs samples opposite sides of the breakpoint, at x = 1/4 and 3/4.
        const ONE: i32 = 1 << 16;
        let cases: &[(u16, &[i32], [f64; 2])] = &[
            (0, &[2 * ONE], [0.0625, 0.5625]),
            (1, &[ONE, ONE, -ONE / 2], [0.0, 0.25]),
            (2, &[ONE, ONE, -ONE / 2, ONE / 8], [0.125, 0.375]),
            (3, &[2 * ONE, ONE, 0, ONE / 2, ONE / 2], [0.125, 0.5625]),
            (
                4,
                &[2 * ONE, ONE, 0, ONE / 2, ONE / 2, ONE / 8, ONE / 8],
                [0.25, 0.6875],
            ),
        ];
        for &(kind, coefficients, expected) in cases {
            let mut tag = b"para\0\0\0\0".to_vec();
            tag.extend_from_slice(&kind.to_be_bytes());
            tag.extend_from_slice(&[0, 0]);
            for coefficient in coefficients {
                tag.extend_from_slice(&coefficient.to_be_bytes());
            }
            let (curve, size) = ToneCurve::parse_with_length(&tag).expect("parametric curve");
            assert_eq!(size, tag.len());
            assert_near(curve.eval(0.25), expected[0], 1e-12);
            assert_near(curve.eval(0.75), expected[1], 1e-12);
            assert_near(curve.invert().eval(expected[1]), 0.75, 0.001);
            tag.pop();
            assert!(ToneCurve::parse(&tag).is_none());
        }
    }

    #[test]
    fn sampled_curves_interpolate_and_invert_in_both_directions() {
        for samples in [[0u16, 16384, 65535], [65535, 16384, 0]] {
            let mut tag = b"curv\0\0\0\0\0\0\0\x03".to_vec();
            for sample in samples {
                tag.extend_from_slice(&sample.to_be_bytes());
            }
            let (curve, size) = ToneCurve::parse_with_length(&tag).expect("sampled curve");
            assert_eq!(size, 20); // The 18-byte tag is padded inside a curve list.
            let inverse = curve.invert();
            for x in [0.0, 0.25, 0.5, 0.75, 1.0] {
                assert_near(inverse.eval(curve.eval(x)), x, 0.001);
            }
            assert_near(
                curve.eval(0.25),
                f64::from(samples[0]) / 131_070.0 + 8192.0 / 65535.0,
                1e-12,
            );
        }
    }

    #[test]
    fn color_lookup_tables_interpolate_each_axis_and_output_channel() {
        // A linear ramp has the same interpolated value in a 3-D RGB cube and the
        // corresponding slice of a 4-D CMYK cube. The second output is its complement.
        for dimensions in [3, 4] {
            let mut data = Vec::new();
            let weights = [0.5, 0.25, 0.125, 0.0625];
            for corner in 0..(1usize << dimensions) {
                let value: f64 = weights
                    .iter()
                    .take(dimensions)
                    .enumerate()
                    .filter(|(axis, _)| corner & (1 << (dimensions - 1 - axis)) != 0)
                    .map(|(_, weight)| weight)
                    .sum();
                data.extend([value, 1.0 - value]);
            }
            let clut = Clut::new(dimensions, 2, vec![2; dimensions], data).expect("ramp CLUT");
            let mut out = [0.0; MAX_CHANNELS];
            clut.eval(&[0.25, 0.5, 0.75, 0.5], &mut out);
            let expected = if dimensions == 3 { 0.34375 } else { 0.375 };
            assert_near(out[0], expected, 1e-12);
            assert_near(out[1], 1.0 - expected, 1e-12);
        }
        assert!(Clut::new(3, 1, vec![2, 1, 2], vec![0.0; 4]).is_none());
        assert!(Clut::new(3, 1, vec![2; 3], vec![0.0; 7]).is_none());
    }

    fn gray_lut(signature: u32, endpoints: [u8; 2]) -> Vec<u8> {
        let mut tag = Vec::from(signature.to_be_bytes());
        tag.extend([0, 0, 0, 0, 1, 1, 2, 0]); // one input, one output, two grid points
        tag.extend([0; 36]); // the matrix only applies to XYZ inputs
        if signature == TYPE_MFT1 {
            tag.extend(0..=u8::MAX);
            tag.extend(endpoints);
            tag.extend(0..=u8::MAX);
        } else {
            tag.extend([0, 2, 0, 2]); // two entries per input/output curve
            let [a, b] = endpoints.map(|point| u16::from(point) * 257);
            for sample in [0u16, u16::MAX, a, b, 0, u16::MAX] {
                tag.extend(sample.to_be_bytes());
            }
        }
        tag
    }

    fn profile(class: u32, space: u32, pcs: u32, tags: Vec<(u32, Vec<u8>)>) -> IccProfile {
        let mut header = [0; 128];
        header[8] = 4;
        header[12..16].copy_from_slice(&class.to_be_bytes());
        header[16..20].copy_from_slice(&space.to_be_bytes());
        header[20..24].copy_from_slice(&pcs.to_be_bytes());
        header[36..40].copy_from_slice(b"acsp");
        let data = IccProfile { header, tags }.to_bytes();
        IccProfile::from_bytes(&data).expect("valid serialized profile")
    }

    #[test]
    fn device_links_select_intent_and_preserve_alpha_through_the_chain() {
        let link = profile(
            CLASS_LINK,
            CS_GRAY,
            CS_GRAY,
            vec![
                (TAG_A2B0, gray_lut(TYPE_MFT1, [255, 0])),
                (TAG_A2B1, gray_lut(TYPE_MFT2, [0, 255])),
            ],
        );
        let format = PixelFormat::from_raw((3 << 16) | (1 << 7) | (1 << 3) | 1);
        let input = [0, 15, 42, 75, 255, 128];
        let inverse = [255, 15, 213, 75, 0, 128];
        for (intent, count, expected) in [
            (-1, 1, inverse),
            (0, 2, input),
            (2, 3, inverse),
            (1, 1, input),
            (3, 3, input),
        ] {
            let profiles = vec![link.clone(); count];
            let transform = ColorTransform::compile(&profiles, intent, format, format).unwrap();
            let mut result = [0; 6];
            transform.transform_row(&input, &mut result, 3);
            assert_eq!(result, expected, "intent {intent}, {count} links");
        }
    }

    #[test]
    fn absolute_colorimetric_scales_xyz_by_media_white_points() {
        use super::super::icc::CLASS_COLORSPACE;

        let white = |xyz: [i32; 3]| {
            let mut tag = b"XYZ \0\0\0\0".to_vec();
            for fixed in xyz {
                tag.extend(fixed.to_be_bytes());
            }
            (TAG_WTPT, tag)
        };
        let src = profile(
            CLASS_COLORSPACE,
            CS_XYZ,
            CS_XYZ,
            vec![white([32768, 65536, 98304])],
        );
        let dst = profile(CLASS_COLORSPACE, CS_XYZ, CS_XYZ, vec![white([65536; 3])]);
        let format = PixelFormat::from_raw((9 << 16) | (3 << 3) | 1);
        let input = [80, 40, 60];
        for (intent, expected) in [(1, input), (3, [40, 40, 90])] {
            let transform =
                ColorTransform::compile(&[src.clone(), dst.clone()], intent, format, format)
                    .unwrap();
            let mut result = [0; 3];
            transform.transform_row(&input, &mut result, 1);
            assert_eq!(result, expected);
        }

        let lab = profile(CLASS_ABSTRACT, CS_LAB, CS_LAB, Vec::new());
        let with_abstract = ColorTransform::compile(&[src, lab, dst], 1, format, format).unwrap();
        let mut result = [0; 3];
        with_abstract.transform_row(&input, &mut result, 1);
        assert_eq!(
            result, input,
            "the connection through Lab must preserve XYZ"
        );
    }

    #[test]
    fn lab_and_xyz_profiles_convert_neutral_patches_in_both_directions() {
        use super::super::icc::CLASS_COLORSPACE;

        let lab = profile(CLASS_ABSTRACT, CS_LAB, CS_LAB, Vec::new());
        let xyz = profile(CLASS_COLORSPACE, CS_XYZ, CS_XYZ, Vec::new());
        let lab8 = PixelFormat::from_raw((10 << 16) | (3 << 3) | 1);
        let xyz16 = PixelFormat::from_raw((9 << 16) | (3 << 3) | 2);
        let patches = [0, 128, 128, 128, 128, 128, 255, 128, 128];
        let forward = ColorTransform::compile(&[lab.clone(), xyz.clone()], 1, lab8, xyz16).unwrap();
        let mut encoded = [0; 18];
        forward.transform_row(&patches, &mut encoded, 3);
        let samples: Vec<_> = encoded
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_ne_bytes)
            .collect();
        // Neutral Lab maps to the D50 white point scaled by relative luminance.
        let expected = [0, 0, 0, 5871, 6089, 5023, 31595, 32768, 27031];
        for (sample, reference) in samples.iter().zip(expected) {
            assert!(sample.abs_diff(reference) <= 1, "{samples:?}");
        }
        let inverse = ColorTransform::compile(&[xyz, lab], 1, xyz16, lab8).unwrap();
        let mut restored = [0; 9];
        inverse.transform_row(&encoded, &mut restored, 3);
        assert_eq!(restored, patches);
    }

    #[test]
    fn legacy_icc_lut_tags_interpolate_between_inverted_endpoints() {
        for signature in [TYPE_MFT1, TYPE_MFT2] {
            let mut tag = gray_lut(signature, [255, 0]);
            let mut stages = Vec::new();
            assert!(parse_mft1_or_mft2(&tag, false, &mut stages).is_some());
            for input in [0.0, 0.25, 0.5, 1.0] {
                let mut color = [0.0; MAX_CHANNELS];
                color[0] = input;
                for stage in &stages {
                    stage.apply(&mut color);
                }
                assert_near(color[0], 1.0 - input, 1e-12);
            }
            tag.pop();
            assert!(parse_mft1_or_mft2(&tag, false, &mut Vec::new()).is_none());
        }
    }

    #[test]
    fn icc_v4_luts_apply_matrix_and_color_table_in_tag_order() {
        let identity = b"curv\0\0\0\0\0\0\0\0".repeat(3);
        for precision in [1u8, 2] {
            for signature in [TYPE_MAB, TYPE_MBA] {
                let mut tag = Vec::from(signature.to_be_bytes());
                tag.extend([0, 0, 0, 0, 3, 3, 0, 0]);
                // B curves, matrix, M curves, CLUT, and A curves follow the header.
                let a_offset = 152 + 20 + 24 * u32::from(precision);
                for offset in [32u32, 68, 116, 152, a_offset] {
                    tag.extend(offset.to_be_bytes());
                }
                tag.extend(&identity);
                for fixed in [0x8000i32, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0] {
                    tag.extend(fixed.to_be_bytes());
                }
                tag.extend(&identity);
                tag.extend([2, 2, 2]); // 2x2x2 grid
                tag.extend([0; 13]);
                tag.extend([precision, 0, 0, 0]);
                for corner in 0..8 {
                    for axis in [4, 2, 1] {
                        let byte = if corner & axis == 0 { 255 } else { 0 };
                        tag.push(byte);
                        if precision == 2 {
                            tag.push(byte);
                        }
                    }
                }
                tag.extend(&identity);
                let mut stages = Vec::new();
                assert!(parse_mab_or_mba(&tag, &mut stages).is_some());
                let mut color = [0.0; MAX_CHANNELS];
                color[..3].copy_from_slice(&[0.25, 0.5, 0.75]);
                for stage in stages {
                    stage.apply(&mut color);
                }
                // mAB halves red after inversion, mBA halves red before inversion.
                let red = if signature == TYPE_MAB { 0.375 } else { 0.875 };
                assert_near(color[0], red, 1e-12);
                assert_near(color[1], 0.5, 1e-12);
                assert_near(color[2], 0.25, 1e-12);
                tag.truncate(152 + 20);
                assert!(parse_mab_or_mba(&tag, &mut Vec::new()).is_none());
            }
        }
    }

    #[test]
    fn lab_encodings_preserve_the_d50_black_and_white_points() {
        for (encode, decode, white_code) in [
            (
                Stage::PhysToNormV2Lab,
                Stage::NormV2ToPhysLab,
                65280.0 / 65535.0,
            ),
            (Stage::PhysToNormV4Lab, Stage::NormV4ToPhysLab, 1.0),
        ] {
            for (xyz, lightness) in [([0.0; 3], 0.0), (D50, 100.0)] {
                let mut value = [0.0; MAX_CHANNELS];
                let lab = xyz_to_lab(xyz);
                assert_near(lab[0], lightness, 1e-9);
                assert_near(lab[1], 0.0, 1e-9);
                assert_near(lab[2], 0.0, 1e-9);
                value[..3].copy_from_slice(&lab);
                encode.apply(&mut value);
                assert_near(value[0], white_code * lightness / 100.0, 1e-9);
                decode.apply(&mut value);
                let decoded = lab_to_xyz([value[0], value[1], value[2]]);
                for (actual, expected) in decoded.into_iter().zip(xyz) {
                    assert_near(actual, expected, 1e-9);
                }
            }
        }
    }

    #[test]
    #[expect(clippy::too_many_lines)]
    fn test_engine_edge_cases_luts_and_chains() {
        use super::super::icc::{
            CLASS_COLORSPACE, CLASS_DISPLAY, CS_RGB, TAG_B_TRC, TAG_B_XYZ, TAG_B2A0, TAG_B2A1,
            TAG_B2A2, TAG_G_TRC, TAG_G_XYZ, TAG_K_TRC, TAG_R_TRC, TAG_R_XYZ,
        };

        // ToneCurve parse/parse_with_length/eval/invert edge cases
        let mut short_curv = b"curv\0\0\0\0\0\0\0\x05".to_vec();
        short_curv.extend([0u8; 4]);
        assert!(ToneCurve::parse(&short_curv).is_none());
        let mut bad_para = b"para\0\0\0\0\0\x09\0\0".to_vec();
        bad_para.extend([0u8; 28]);
        assert!(ToneCurve::parse(&bad_para).is_none());
        assert!(ToneCurve::parse_with_length(&bad_para).is_none());
        assert!(ToneCurve::parse(b"xxxx\0\0\0\0\0\0\0\0").is_none());
        assert!(ToneCurve::parse_with_length(b"xxxx\0\0\0\0\0\0\0\0").is_none());
        let unknown_para = ToneCurve::Parametric {
            func_type: 99,
            params: [0.0; 7],
        };
        assert_near(unknown_para.eval(0.4), 0.4, 1e-12);
        assert!(matches!(ToneCurve::Identity.invert(), ToneCurve::Identity));

        // eval_1d_table and invert_monotonic_table edge cases
        assert_near(eval_1d_table(&[], 0.3), 0.3, 1e-12);
        assert_near(eval_1d_table(&[0.7], 0.3), 0.7, 1e-12);
        assert_near(invert_sampled(&[0.5], 0.25, true), 0.25, 1e-12);
        assert_near(invert_sampled(&[0.5, 0.5, 0.5], 0.5, true), 0.0, 1e-12);
        assert_near(
            invert_sampled(&[0.8, 0.5, 0.5, 0.2], 0.5, false),
            2.0 / 3.0,
            1e-9,
        );

        // Clut validation + 1D/2D evaluation
        assert!(Clut::new(0, 1, vec![], vec![]).is_none());
        assert!(Clut::new(1, 0, vec![2], vec![]).is_none());
        assert!(Clut::new(2, 1, vec![2], vec![0.0; 2]).is_none());
        let clut_2d = Clut::new(2, 1, vec![2, 2], vec![0.0, 0.5, 0.5, 1.0]).expect("2d");
        let mut out = [0.0; MAX_CHANNELS];
        clut_2d.eval(&[0.5, 0.5], &mut out);
        assert_near(out[0], 0.5, 1e-12);

        // Singular 3x3 matrix inversion
        assert!(invert_3x3([[0.0; 3]; 3]).is_none());

        // parse_mft1_or_mft2 edge cases: bad sig, 0 channels, in_entries < 2, XYZ matrix, grid == 1, grid == 0 with in_ch != out_ch
        assert!(
            parse_mft1_or_mft2(b"xxxx\0\0\0\0\x01\x01\x02\0", false, &mut Vec::new()).is_none()
        );
        assert!(
            parse_mft1_or_mft2(b"mft1\0\0\0\0\x00\x01\x02\0", false, &mut Vec::new()).is_none()
        );
        let mut mft2_bad_ent = Vec::from(TYPE_MFT2.to_be_bytes());
        mft2_bad_ent.extend([0, 0, 0, 0, 1, 1, 2, 0]);
        mft2_bad_ent.extend([0; 36]);
        mft2_bad_ent.extend([0, 1, 0, 2]); // in_entries = 1 < 2
        assert!(parse_mft1_or_mft2(&mft2_bad_ent, false, &mut Vec::new()).is_none());

        // mft1 & mft2 with grid == 1, and XYZ non-identity matrix
        for sig in [TYPE_MFT1, TYPE_MFT2] {
            let mut tag = Vec::from(sig.to_be_bytes());
            tag.extend([0, 0, 0, 0, 3, 3, 1, 0]); // 3 in, 3 out, grid=1
            // Non-identity diagonal 0.5 matrix
            for v in [0x8000i32, 0, 0, 0, 0x8000, 0, 0, 0, 0x8000] {
                tag.extend(v.to_be_bytes());
            }
            if sig == TYPE_MFT1 {
                tag.extend(std::iter::repeat_n(0u8..=255, 3).flatten());
                tag.extend([128u8, 64, 32]); // grid=1 -> 1^3 * 3 bytes
                tag.extend(std::iter::repeat_n(0u8..=255, 3).flatten());
            } else {
                tag.extend([0, 2, 0, 2]);
                for _ in 0..3 {
                    tag.extend(0u16.to_be_bytes());
                    tag.extend(u16::MAX.to_be_bytes());
                }
                for sample in [1000u16, 2000, 3000] {
                    tag.extend(sample.to_be_bytes());
                }
                for _ in 0..3 {
                    tag.extend(0u16.to_be_bytes());
                    tag.extend(u16::MAX.to_be_bytes());
                }
            }
            let mut stages = Vec::new();
            assert!(parse_mft1_or_mft2(&tag, true, &mut stages).is_some());
            assert!(stages.iter().any(|s| matches!(s, Stage::Matrix3x3 { .. })));
        }

        // grid == 0 with in_ch != out_ch
        let mut mft1_grid0 = Vec::from(TYPE_MFT1.to_be_bytes());
        mft1_grid0.extend([0, 0, 0, 0, 1, 3, 0, 0]);
        mft1_grid0.extend([0; 36]);
        mft1_grid0.extend(0u8..=255);
        mft1_grid0.extend(std::iter::repeat_n(0u8..=255, 3).flatten());
        assert!(parse_mft1_or_mft2(&mft1_grid0, false, &mut Vec::new()).is_none());

        // parse_mab_or_mba errors: bad sig, 0 channels, grid < 2, bad precision
        assert!(parse_mab_or_mba(b"xxxx\0\0\0\0\x01\x01\0\0", &mut Vec::new()).is_none());
        assert!(parse_mab_or_mba(b"mAB \0\0\0\0\x00\x01\0\0", &mut Vec::new()).is_none());
        for (grid_pt, prec) in [(1u8, 1u8), (2, 3)] {
            let mut bad_mab = Vec::from(TYPE_MAB.to_be_bytes());
            bad_mab.extend([0, 0, 0, 0, 1, 1, 0, 0]);
            for off in [0u32, 0, 0, 32, 0] {
                bad_mab.extend(off.to_be_bytes());
            }
            bad_mab.push(grid_pt);
            bad_mab.extend([0; 15]);
            bad_mab.extend([prec, 0, 0, 0]);
            bad_mab.extend([0; 16]);
            assert!(parse_mab_or_mba(&bad_mab, &mut Vec::new()).is_none());
        }

        // Helpers to build tags
        let make_xyz = |x: i32, y: i32, z: i32| {
            let mut t = b"XYZ \0\0\0\0".to_vec();
            for v in [x, y, z] {
                t.extend(v.to_be_bytes());
            }
            t
        };
        let id_curv = b"curv\0\0\0\0\0\0\0\0".to_vec();
        let make_mab_or_mba = |sig: u32| {
            let mut t = Vec::from(sig.to_be_bytes());
            t.extend([0, 0, 0, 0, 3, 3, 0, 0]);
            for off in [32u32, 0, 0, 0, 0] {
                t.extend(off.to_be_bytes());
            }
            t.extend(b"curv\0\0\0\0\0\0\0\0".repeat(3));
            t
        };
        let make_3ch_mft = |sig: u32| {
            let mut t = Vec::from(sig.to_be_bytes());
            t.extend([0, 0, 0, 0, 3, 3, 2, 0]);
            t.extend([0; 36]);
            if sig == TYPE_MFT1 {
                t.extend(std::iter::repeat_n(0u8..=255, 3).flatten());
                t.extend([128u8; 8 * 3]);
                t.extend(std::iter::repeat_n(0u8..=255, 3).flatten());
            } else {
                t.extend([0, 2, 0, 2]);
                for _ in 0..3 {
                    t.extend(0u16.to_be_bytes());
                    t.extend(u16::MAX.to_be_bytes());
                }
                for _ in 0..(8 * 3) {
                    t.extend(32768u16.to_be_bytes());
                }
                for _ in 0..3 {
                    t.extend(0u16.to_be_bytes());
                    t.extend(u16::MAX.to_be_bytes());
                }
            }
            t
        };

        let rgb_fmt = PixelFormat::from_raw((4 << 16) | (3 << 3) | 1);
        let gray_fmt = PixelFormat::from_raw((3 << 16) | (1 << 3) | 1);
        let xyz_fmt = PixelFormat::from_raw((9 << 16) | (3 << 3) | 1);
        let lab_fmt = PixelFormat::from_raw((10 << 16) | (3 << 3) | 1);

        let rgb_matrix_lab = profile(
            CLASS_DISPLAY,
            CS_RGB,
            CS_LAB,
            vec![
                (TAG_R_XYZ, make_xyz(28580, 14581, 910)),
                (TAG_G_XYZ, make_xyz(25238, 46982, 6363)),
                (TAG_B_XYZ, make_xyz(9375, 3972, 46783)),
                (TAG_R_TRC, id_curv.clone()),
                (TAG_G_TRC, id_curv.clone()),
                (TAG_B_TRC, id_curv.clone()),
            ],
        );
        let gray_lab = profile(CLASS_DISPLAY, CS_GRAY, CS_LAB, vec![(TAG_K_TRC, id_curv)]);
        let rgb_empty = profile(CLASS_DISPLAY, CS_RGB, CS_XYZ, Vec::new());

        // Format validation error paths in ColorTransform::compile
        assert!(
            ColorTransform::compile(std::slice::from_ref(&rgb_matrix_lab), 0, gray_fmt, rgb_fmt)
                .is_err()
        );
        assert!(
            ColorTransform::compile(std::slice::from_ref(&rgb_matrix_lab), 0, rgb_fmt, gray_fmt)
                .is_err()
        );
        assert!(
            ColorTransform::compile(std::slice::from_ref(&rgb_matrix_lab), 0, xyz_fmt, rgb_fmt)
                .is_err()
        );
        assert!(
            ColorTransform::compile(std::slice::from_ref(&rgb_matrix_lab), 0, rgb_fmt, xyz_fmt)
                .is_err()
        );

        // Single profile: CLASS_DISPLAY (identity), CLASS_ABSTRACT (XYZ and Lab)
        assert!(
            ColorTransform::compile(std::slice::from_ref(&rgb_matrix_lab), 0, rgb_fmt, rgb_fmt)
                .is_ok()
        );
        let abs_xyz = profile(CLASS_ABSTRACT, CS_XYZ, CS_XYZ, Vec::new());
        let abs_lab = profile(CLASS_ABSTRACT, CS_LAB, CS_LAB, Vec::new());
        assert!(
            ColorTransform::compile(std::slice::from_ref(&abs_xyz), 0, xyz_fmt, xyz_fmt).is_ok()
        );
        assert!(
            ColorTransform::compile(std::slice::from_ref(&abs_lab), 0, lab_fmt, lab_fmt).is_ok()
        );

        // Matrix-shaper & Gray with Lab PCS (both A2B and B2A), and empty profile error
        assert!(
            ColorTransform::compile(
                &[rgb_matrix_lab.clone(), gray_lab.clone()],
                0,
                rgb_fmt,
                gray_fmt
            )
            .is_ok()
        );
        assert!(
            ColorTransform::compile(&[gray_lab, rgb_matrix_lab.clone()], 0, gray_fmt, rgb_fmt)
                .is_ok()
        );
        assert!(
            ColorTransform::compile(
                &[rgb_empty.clone(), rgb_matrix_lab.clone()],
                0,
                rgb_fmt,
                rgb_fmt
            )
            .is_err()
        );
        assert!(
            ColorTransform::compile(&[rgb_matrix_lab.clone(), rgb_empty], 0, rgb_fmt, rgb_fmt)
                .is_err()
        );

        // B2A LUT profiles: mft1, mft2, mBA, intent=2 (B2A2), Lab PCS, XYZ PCS, unsupported tag
        for (pcs, b2a_tag, sig_tag) in [
            (CS_XYZ, TAG_B2A0, make_3ch_mft(TYPE_MFT1)),
            (CS_LAB, TAG_B2A1, make_3ch_mft(TYPE_MFT2)),
            (CS_LAB, TAG_B2A2, make_mab_or_mba(TYPE_MBA)),
            (CS_XYZ, TAG_B2A0, make_mab_or_mba(TYPE_MBA)),
        ] {
            let src_p = profile(
                CLASS_DISPLAY,
                CS_RGB,
                pcs,
                vec![(TAG_A2B0, make_mab_or_mba(TYPE_MAB))],
            );
            let dst_p = profile(CLASS_DISPLAY, CS_RGB, pcs, vec![(b2a_tag, sig_tag)]);
            assert!(ColorTransform::compile(&[src_p, dst_p], 2, rgb_fmt, rgb_fmt).is_ok());
        }
        let bad_a2b = profile(
            CLASS_DISPLAY,
            CS_RGB,
            CS_XYZ,
            vec![(TAG_A2B0, b"xxxx\0\0\0\0".to_vec())],
        );
        let bad_b2a = profile(
            CLASS_DISPLAY,
            CS_RGB,
            CS_XYZ,
            vec![(TAG_B2A0, b"xxxx\0\0\0\0".to_vec())],
        );
        assert!(
            ColorTransform::compile(&[bad_a2b, rgb_matrix_lab.clone()], 0, rgb_fmt, rgb_fmt)
                .is_err()
        );
        assert!(
            ColorTransform::compile(&[rgb_matrix_lab.clone(), bad_b2a], 0, rgb_fmt, rgb_fmt)
                .is_err()
        );

        // A2B with Lab input + mft2 / mAB, and Lab PCS with mft2 / mAB
        let lab_mft2_in = profile(
            CLASS_ABSTRACT,
            CS_LAB,
            CS_LAB,
            vec![(TAG_A2B0, make_3ch_mft(TYPE_MFT2))],
        );
        let lab_mab_in = profile(
            CLASS_ABSTRACT,
            CS_LAB,
            CS_LAB,
            vec![(TAG_A2B0, make_mab_or_mba(TYPE_MAB))],
        );
        assert!(ColorTransform::compile(&[lab_mft2_in, lab_mab_in], 0, lab_fmt, lab_fmt).is_ok());

        // 3-profile chains: intermediate CLASS_DISPLAY, intermediate CLASS_LINK (with PCS input),
        // CLASS_ABSTRACT after CLASS_LINK (error), and last CLASS_LINK / CLASS_ABSTRACT
        let link_xyz_to_rgb = profile(
            CLASS_LINK,
            CS_XYZ,
            CS_RGB,
            vec![(TAG_A2B0, make_3ch_mft(TYPE_MFT1))],
        );
        let link_rgb_to_xyz = profile(
            CLASS_LINK,
            CS_RGB,
            CS_XYZ,
            vec![(TAG_A2B0, make_3ch_mft(TYPE_MFT1))],
        );
        let link_xyz_to_xyz = profile(
            CLASS_LINK,
            CS_XYZ,
            CS_XYZ,
            vec![(TAG_A2B0, make_3ch_mft(TYPE_MFT1))],
        );
        // Intermediate device profile
        assert!(
            ColorTransform::compile(
                &[
                    rgb_matrix_lab.clone(),
                    rgb_matrix_lab.clone(),
                    rgb_matrix_lab.clone(),
                ],
                0,
                rgb_fmt,
                rgb_fmt
            )
            .is_ok()
        );
        // Intermediate link with PCS input + last link with PCS input
        assert!(
            ColorTransform::compile(
                &[rgb_matrix_lab.clone(), link_xyz_to_xyz, link_xyz_to_rgb],
                0,
                rgb_fmt,
                rgb_fmt
            )
            .is_ok()
        );
        // Abstract after non-PCS link -> Err("Abstract profile must follow a PCS space")
        assert!(
            ColorTransform::compile(
                &[link_rgb_to_xyz, abs_lab.clone(), abs_xyz.clone()],
                0,
                rgb_fmt,
                xyz_fmt
            )
            .is_err()
        );
        // Last abstract profile with Lab PCS and XYZ PCS
        assert!(
            ColorTransform::compile(&[rgb_matrix_lab.clone(), abs_lab], 0, rgb_fmt, lab_fmt)
                .is_ok()
        );
        assert!(ColorTransform::compile(&[rgb_matrix_lab, abs_xyz], 0, rgb_fmt, xyz_fmt).is_ok());

        // Absolute colorimetric with zero dst white point, identical white points, and Lab PCS
        let zero_wp = profile(
            CLASS_COLORSPACE,
            CS_XYZ,
            CS_XYZ,
            vec![(TAG_WTPT, make_xyz(0, 0, 0))],
        );
        let same_wp = profile(
            CLASS_COLORSPACE,
            CS_XYZ,
            CS_XYZ,
            vec![(TAG_WTPT, make_xyz(65536, 65536, 65536))],
        );
        let diff_lab = profile(
            CLASS_COLORSPACE,
            CS_LAB,
            CS_LAB,
            vec![(TAG_WTPT, make_xyz(32768, 65536, 65536))],
        );
        let std_lab = profile(
            CLASS_COLORSPACE,
            CS_LAB,
            CS_LAB,
            vec![(TAG_WTPT, make_xyz(65536, 65536, 65536))],
        );
        assert!(ColorTransform::compile(&[same_wp.clone(), zero_wp], 3, xyz_fmt, xyz_fmt).is_ok());
        assert!(ColorTransform::compile(&[same_wp.clone(), same_wp], 3, xyz_fmt, xyz_fmt).is_ok());
        assert!(ColorTransform::compile(&[diff_lab, std_lab], 3, lab_fmt, lab_fmt).is_ok());
    }
}
