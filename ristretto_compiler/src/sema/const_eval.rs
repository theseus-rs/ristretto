//! JLS §3.10 numeric literal parsing and JLS §15.29 compile-time constant expression evaluation.

use crate::ast::{AstArena, BinaryOp, ExprId, ExprKind, Literal, PrimitiveKind, TypeRef, UnaryOp};
use crate::types::Type;

/// Compile-time constant value (JLS §15.29).
#[derive(Clone, Debug, PartialEq)]
pub enum ConstValue {
    /// `boolean`
    Bool(bool),
    /// `byte`
    Byte(i8),
    /// `short`
    Short(i16),
    /// `char` (UTF-16 code unit)
    Char(u16),
    /// `int`
    Int(i32),
    /// `long`
    Long(i64),
    /// `float`
    Float(f32),
    /// `double`
    Double(f64),
    /// `java.lang.String`
    String(Vec<u16>),
}

impl ConstValue {
    pub(crate) fn for_declaration(&self, ty: &Type) -> Option<Self> {
        match ty {
            Type::Primitive(kind) => self.cast_to_primitive(*kind),
            _ if ty.is_string() && matches!(self, Self::String(_)) => Some(self.clone()),
            _ => None,
        }
    }

    /// Return the semantic [`Type`] of this constant.
    #[must_use]
    pub fn ty(&self) -> Type {
        match self {
            Self::Bool(_) => Type::Primitive(PrimitiveKind::Boolean),
            Self::Byte(_) => Type::Primitive(PrimitiveKind::Byte),
            Self::Short(_) => Type::Primitive(PrimitiveKind::Short),
            Self::Char(_) => Type::Primitive(PrimitiveKind::Char),
            Self::Int(_) => Type::Primitive(PrimitiveKind::Int),
            Self::Long(_) => Type::Primitive(PrimitiveKind::Long),
            Self::Float(_) => Type::Primitive(PrimitiveKind::Float),
            Self::Double(_) => Type::Primitive(PrimitiveKind::Double),
            Self::String(_) => Type::string(),
        }
    }

    /// Return this value widened to `i32` if it is an `int`-representable constant (`byte`, `short`, `char`, `int`).
    #[must_use]
    pub const fn as_i32(&self) -> Option<i32> {
        match *self {
            Self::Byte(v) => Some(v as i32),
            Self::Short(v) => Some(v as i32),
            Self::Char(v) => Some(v as i32),
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    /// Return this value widened to `i64` if integral.
    #[must_use]
    pub const fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Byte(v) => Some(v as i64),
            Self::Short(v) => Some(v as i64),
            Self::Char(v) => Some(v as i64),
            Self::Int(v) => Some(v as i64),
            Self::Long(v) => Some(v),
            _ => None,
        }
    }

    /// Return this value widened to `f64` if numeric.
    #[must_use]
    #[expect(clippy::cast_precision_loss, reason = "JLS §5.1.2 widening to double")]
    pub const fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Byte(v) => Some(v as f64),
            Self::Short(v) => Some(v as f64),
            Self::Char(v) => Some(v as f64),
            Self::Int(v) => Some(v as f64),
            Self::Long(v) => Some(v as f64),
            Self::Float(v) => Some(v as f64),
            Self::Double(v) => Some(v),
            _ => None,
        }
    }

    /// Format this constant as Java's `String.valueOf(...)` for compile-time String concatenation.
    #[must_use]
    pub fn to_java_string(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Byte(v) => v.to_string(),
            Self::Short(v) => v.to_string(),
            Self::Char(c) => char::from_u32(u32::from(*c))
                .map_or_else(|| "\u{FFFD}".to_string(), |ch| ch.to_string()),
            Self::Int(v) => v.to_string(),
            Self::Long(v) => v.to_string(),
            Self::Float(v) => format_java_float(*v),
            Self::Double(v) => format_java_double(*v),
            Self::String(s) => String::from_utf16_lossy(s),
        }
    }

    /// Java concatenation preserves every UTF-16 code unit, including isolated surrogates.
    pub(crate) fn string_units(&self) -> Vec<u16> {
        match self {
            Self::String(s) => s.clone(),
            Self::Char(unit) => vec![*unit],
            _ => self.to_java_string().encode_utf16().collect(),
        }
    }

    /// Cast a numeric/boolean constant to a target primitive kind (JLS §5.5).
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "exact JLS §5.1.3 primitive narrowing semantics"
    )]
    pub fn cast_to_primitive(&self, target: PrimitiveKind) -> Option<Self> {
        if target == PrimitiveKind::Boolean {
            return match self {
                Self::Bool(b) => Some(Self::Bool(*b)),
                _ => None,
            };
        }
        match self {
            Self::Float(f) => Some(match target {
                PrimitiveKind::Byte => Self::Byte(float_to_i32(*f) as i8),
                PrimitiveKind::Short => Self::Short(float_to_i32(*f) as i16),
                PrimitiveKind::Char => Self::Char(float_to_i32(*f) as u16),
                PrimitiveKind::Int => Self::Int(float_to_i32(*f)),
                PrimitiveKind::Long => Self::Long(float_to_i64(*f)),
                PrimitiveKind::Float => Self::Float(*f),
                PrimitiveKind::Double => Self::Double(f64::from(*f)),
                PrimitiveKind::Boolean => return None,
            }),
            Self::Double(d) => Some(match target {
                PrimitiveKind::Byte => Self::Byte(double_to_i32(*d) as i8),
                PrimitiveKind::Short => Self::Short(double_to_i32(*d) as i16),
                PrimitiveKind::Char => Self::Char(double_to_i32(*d) as u16),
                PrimitiveKind::Int => Self::Int(double_to_i32(*d)),
                PrimitiveKind::Long => Self::Long(double_to_i64(*d)),
                PrimitiveKind::Float => Self::Float(*d as f32),
                PrimitiveKind::Double => Self::Double(*d),
                PrimitiveKind::Boolean => return None,
            }),
            _ => {
                let v = self.as_i64()?;
                Some(match target {
                    PrimitiveKind::Byte => Self::Byte(v as i8),
                    PrimitiveKind::Short => Self::Short(v as i16),
                    PrimitiveKind::Char => Self::Char(v as u16),
                    PrimitiveKind::Int => Self::Int(v as i32),
                    PrimitiveKind::Long => Self::Long(v),
                    PrimitiveKind::Float => Self::Float(v as f32),
                    PrimitiveKind::Double => Self::Double(v as f64),
                    PrimitiveKind::Boolean => return None,
                })
            }
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "JVM f2i saturation semantics"
)]
fn float_to_i32(f: f32) -> i32 {
    if f.is_nan() {
        0
    } else if f >= i32::MAX as f32 {
        i32::MAX
    } else if f <= i32::MIN as f32 {
        i32::MIN
    } else {
        f as i32
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "JVM f2l saturation semantics"
)]
fn float_to_i64(f: f32) -> i64 {
    if f.is_nan() {
        0
    } else if f >= i64::MAX as f32 {
        i64::MAX
    } else if f <= i64::MIN as f32 {
        i64::MIN
    } else {
        f as i64
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "JVM d2i saturation semantics"
)]
fn double_to_i32(d: f64) -> i32 {
    if d.is_nan() {
        0
    } else if d >= f64::from(i32::MAX) {
        i32::MAX
    } else if d <= f64::from(i32::MIN) {
        i32::MIN
    } else {
        d as i32
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "JVM d2l saturation semantics"
)]
fn double_to_i64(d: f64) -> i64 {
    if d.is_nan() {
        0
    } else if d >= i64::MAX as f64 {
        i64::MAX
    } else if d <= i64::MIN as f64 {
        i64::MIN
    } else {
        d as i64
    }
}

// Rust's shortest formatting can round an exact decimal tie upwards. Use
// its length, then round at that precision (ties to even). Java considers
// at least two significant digits when selecting a scientific mantissa.
fn java_decimal<T>(v: T, fixed: bool) -> String
where
    T: std::fmt::Display + std::fmt::UpperExp + std::str::FromStr + PartialEq + Copy,
{
    let shortest = if fixed {
        v.to_string()
    } else {
        format!("{v:E}")
    };
    let mantissa = shortest
        .split_once('E')
        .map_or(shortest.as_str(), |(m, _)| m);
    let digits = mantissa
        .split_once('.')
        .map_or(1, |(_, fraction)| fraction.len());
    let nearest = if fixed {
        format!("{v:.digits$}")
    } else {
        format!("{v:.digits$E}")
    };
    // At a power of two the rounding interval can be asymmetric.
    if nearest.parse::<T>().is_ok_and(|n| n == v) {
        nearest
    } else {
        shortest
    }
}

fn format_java_float(v: f32) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v.is_infinite() {
        if v.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        }
    } else if v == 0.0 {
        if v.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        }
    } else {
        java_decimal(v, (1e-3..1e7).contains(&v.abs()))
    }
}

fn format_java_double(v: f64) -> String {
    if v.is_nan() {
        "NaN".to_string()
    } else if v.is_infinite() {
        if v.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        }
    } else if v == 0.0 {
        if v.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        }
    } else {
        java_decimal(v, (1e-3..1e7).contains(&v.abs()))
    }
}

/// Parse a Java `int` literal (allowing `2147483648` ONLY when `negated == true`).
///
/// # Errors
use std::borrow::Cow;

fn strip_underscores(s: &str) -> Cow<'_, str> {
    if s.as_bytes().contains(&b'_') {
        Cow::Owned(s.chars().filter(|&c| c != '_').collect())
    } else {
        Cow::Borrowed(s)
    }
}

/// Parse an integer token spelling once during parsing into a compact `Copy` [`Literal`].
#[must_use]
pub(crate) fn parse_int_ast_literal(raw: &str) -> Literal {
    let is_long = raw.ends_with(['l', 'L']);
    if is_long {
        match parse_long_literal(raw, false) {
            Ok(v) => Literal::Long(v),
            Err(_) => {
                if parse_long_literal(raw, true) == Ok(i64::MIN) {
                    Literal::NegOnlyLongMin(crate::intern::Symbol::intern(raw))
                } else {
                    Literal::InvalidInt {
                        raw: crate::intern::Symbol::intern(raw),
                        is_long: true,
                    }
                }
            }
        }
    } else {
        match parse_int_literal(raw, false) {
            Ok(v) => Literal::Int(v),
            Err(_) => {
                if parse_int_literal(raw, true) == Ok(i32::MIN) {
                    Literal::NegOnlyIntMin(crate::intern::Symbol::intern(raw))
                } else {
                    Literal::InvalidInt {
                        raw: crate::intern::Symbol::intern(raw),
                        is_long: false,
                    }
                }
            }
        }
    }
}

/// Parse a floating-point token spelling once during parsing into a compact `Copy` [`Literal`].
#[must_use]
pub(crate) fn parse_float_ast_literal(raw: &str) -> Literal {
    let is_float = raw.ends_with(['f', 'F']);
    match parse_float_or_double(raw, is_float) {
        Ok(ConstValue::Float(f)) => Literal::Float(f.to_bits()),
        Ok(ConstValue::Double(d)) => Literal::Double(d.to_bits()),
        _ => Literal::InvalidFloat {
            raw: crate::intern::Symbol::intern(raw),
            is_float,
        },
    }
}

/// # Errors
///
/// Returns a `javac`-aligned error string on overflow or invalid digits.
#[expect(
    clippy::cast_possible_wrap,
    reason = "hex/octal/binary literals use two's complement bit patterns"
)]
pub fn parse_int_literal(raw: &str, negated: bool) -> Result<i32, String> {
    let clean = strip_underscores(raw);
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        let v =
            u32::from_str_radix(hex, 16).map_err(|_| format!("integer number too large: {raw}"))?;
        let i = v as i32;
        return Ok(if negated { i.wrapping_neg() } else { i });
    }
    if let Some(bin) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        let v =
            u32::from_str_radix(bin, 2).map_err(|_| format!("integer number too large: {raw}"))?;
        let i = v as i32;
        return Ok(if negated { i.wrapping_neg() } else { i });
    }
    if clean.starts_with('0') && clean.len() > 1 {
        let v = u32::from_str_radix(&clean, 8)
            .map_err(|_| format!("integer number too large: {raw}"))?;
        let i = v as i32;
        return Ok(if negated { i.wrapping_neg() } else { i });
    }
    let v: u64 = clean
        .parse()
        .map_err(|_| format!("integer number too large: {raw}"))?;
    if negated {
        if v == 2_147_483_648 {
            return Ok(i32::MIN);
        }
        if v > 2_147_483_647 {
            return Err(format!("integer number too large: -{raw}"));
        }
        Ok(-(i32::try_from(v).unwrap_or(0)))
    } else {
        if v > 2_147_483_647 {
            return Err(format!("integer number too large: {raw}"));
        }
        Ok(i32::try_from(v).unwrap_or(0))
    }
}

/// Parse a Java `long` literal (stripping trailing `l`/`L`, allowing `9223372036854775808L` ONLY when `negated == true`).
///
/// # Errors
///
/// Returns a `javac`-aligned error string on overflow or invalid digits.
#[expect(
    clippy::cast_possible_wrap,
    reason = "hex/octal/binary long literals use two's complement bit patterns"
)]
pub fn parse_long_literal(raw: &str, negated: bool) -> Result<i64, String> {
    let trimmed = raw.trim_end_matches(['l', 'L']);
    let clean = strip_underscores(trimmed);
    if let Some(hex) = clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        let v =
            u64::from_str_radix(hex, 16).map_err(|_| format!("integer number too large: {raw}"))?;
        let i = v as i64;
        return Ok(if negated { i.wrapping_neg() } else { i });
    }
    if let Some(bin) = clean
        .strip_prefix("0b")
        .or_else(|| clean.strip_prefix("0B"))
    {
        let v =
            u64::from_str_radix(bin, 2).map_err(|_| format!("integer number too large: {raw}"))?;
        let i = v as i64;
        return Ok(if negated { i.wrapping_neg() } else { i });
    }
    if clean.starts_with('0') && clean.len() > 1 {
        let v = u64::from_str_radix(&clean, 8)
            .map_err(|_| format!("integer number too large: {raw}"))?;
        let i = v as i64;
        return Ok(if negated { i.wrapping_neg() } else { i });
    }
    let v: u128 = clean
        .parse()
        .map_err(|_| format!("integer number too large: {raw}"))?;
    if negated {
        if v == 9_223_372_036_854_775_808 {
            return Ok(i64::MIN);
        }
        if v > 9_223_372_036_854_775_807 {
            return Err(format!("integer number too large: -{raw}"));
        }
        Ok(-(i64::try_from(v).unwrap_or(0)))
    } else {
        if v > 9_223_372_036_854_775_807 {
            return Err(format!("integer number too large: {raw}"));
        }
        Ok(i64::try_from(v).unwrap_or(0))
    }
}

/// Parse a Java `float` or `double` literal (decimal or hexadecimal `0x1.fp3`).
///
/// # Errors
///
/// Reports malformed literals, overflow to infinity and nonzero literals that round to zero.
pub fn parse_float_or_double(raw: &str, is_float: bool) -> Result<ConstValue, String> {
    let trimmed = raw.trim_end_matches(['f', 'F', 'd', 'D']);
    let clean = strip_underscores(trimmed);
    let is_hex = clean.starts_with("0x") || clean.starts_with("0X");

    if is_float {
        let f: f32 = if is_hex {
            parse_hex_float_f32(&clean)
                .ok_or_else(|| format!("malformed floating-point literal: {raw}"))?
        } else {
            clean
                .parse::<f32>()
                .map_err(|_| format!("malformed floating-point literal: {raw}"))?
        };
        if f == 0.0 && has_nonzero_mantissa_digit(&clean, is_hex) {
            return Err(format!("floating-point number too small: {raw}"));
        }
        if f.is_infinite() {
            return Err(format!("floating-point number too large: {raw}"));
        }
        Ok(ConstValue::Float(f))
    } else {
        let d: f64 = if is_hex {
            parse_hex_float_f64(&clean)
                .ok_or_else(|| format!("malformed floating-point literal: {raw}"))?
        } else {
            clean
                .parse::<f64>()
                .map_err(|_| format!("malformed floating-point literal: {raw}"))?
        };
        if d == 0.0 && has_nonzero_mantissa_digit(&clean, is_hex) {
            return Err(format!("floating-point number too small: {raw}"));
        }
        if d.is_infinite() {
            return Err(format!("floating-point number too large: {raw}"));
        }
        Ok(ConstValue::Double(d))
    }
}

fn has_nonzero_mantissa_digit(clean: &str, is_hex: bool) -> bool {
    let (digits, radix) = if is_hex {
        let hex = clean
            .strip_prefix("0x")
            .or_else(|| clean.strip_prefix("0X"))
            .unwrap_or(clean);
        (hex.split(['p', 'P']).next().unwrap_or(""), 16)
    } else {
        (clean.split(['e', 'E']).next().unwrap_or(""), 10)
    };
    digits
        .chars()
        .any(|c| c.to_digit(radix).is_some_and(|d| d != 0))
}

/// Exact IEEE-754 round-to-nearest-even hex floating-point bit constructor for both `f32` and `f64`.
///
/// Avoids double-rounding (`f64 -> f32`) and intermediate `powi` overflow/underflow on extreme
/// exponents such as `0x0.1p1027` or `0x100000p-1090`.
fn parse_hex_float_bits(s: &str, sig_bits: u32, exp_bits: u32, bias: i64) -> Option<u64> {
    let body = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    let p_idx = body.find(['p', 'P'])?;
    let mantissa_str = body.get(..p_idx)?;
    let exp_str = body.get(p_idx + 1..)?;
    // Parse signed binary exponent, saturating huge valid digit strings instead of failing.
    let exp: i64 = parse_signed_hex_exponent(exp_str)?;

    let (int_part, frac_part) = mantissa_str.split_once('.').unwrap_or((mantissa_str, ""));
    let mut digits: Vec<u8> = Vec::with_capacity(int_part.len() + frac_part.len());
    for ch in int_part.chars() {
        digits.push(u8::try_from(ch.to_digit(16)?).ok()?);
    }
    let int_len = digits.len();
    for ch in frac_part.chars() {
        digits.push(u8::try_from(ch.to_digit(16)?).ok()?);
    }

    // Locate first non-zero hex digit.
    let Some(first_nz) = digits.iter().position(|&d| d != 0) else {
        return Some(0);
    };
    let first_digit = *digits.get(first_nz)?;
    let lz_in_nibble = u32::from(first_digit).leading_zeros() - 28; // 0..=3
    let nibbles_before_point = i64::try_from(int_len).ok()? - 1 - i64::try_from(first_nz).ok()?;
    let msb_exp = exp
        .saturating_add(nibbles_before_point.saturating_mul(4))
        .saturating_add(i64::from(3 - lz_in_nibble));

    // Extract top `sig_bits` significand bits + guard bit + sticky bit.
    let mut sig: u64 = 0;
    let mut bits_collected: u32 = 0;
    let mut guard = false;
    let mut sticky = false;

    for (idx, &nib) in digits.iter().enumerate().skip(first_nz) {
        let start_bit = if idx == first_nz { 3 - lz_in_nibble } else { 3 };
        for bit_pos in (0..=start_bit).rev() {
            let bit = ((nib >> bit_pos) & 1) != 0;
            if bits_collected < sig_bits {
                sig = (sig << 1) | u64::from(bit);
                bits_collected += 1;
            } else if bits_collected == sig_bits {
                guard = bit;
                bits_collected += 1;
            } else if bit {
                sticky = true;
            }
        }
    }
    if bits_collected < sig_bits {
        sig <<= sig_bits - bits_collected;
    }

    let min_normal_exp = 1 - bias;
    let max_biased_exp = (1u64 << exp_bits) - 1;

    if msb_exp < min_normal_exp {
        // Subnormal or underflow to zero.
        let shift = min_normal_exp.saturating_sub(msb_exp);
        if shift > i64::from(sig_bits) + 1 {
            return Some(0);
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "shift is bounded by sig_bits + 1 <= 54"
        )]
        let shift_u32 = shift as u32;
        if guard {
            sticky = true;
        }
        let (shifted_sig, new_guard, dropped_nonzero) = if shift_u32 == sig_bits + 1 {
            (0, false, sig != 0)
        } else if shift_u32 == sig_bits {
            let g = (sig >> (sig_bits - 1)) & 1 != 0;
            let low_mask = (1u64 << (sig_bits - 1)) - 1;
            (0, g, (sig & low_mask) != 0)
        } else {
            let g = (sig >> (shift_u32 - 1)) & 1 != 0;
            let low_mask = (1u64 << (shift_u32 - 1)) - 1;
            (sig >> shift_u32, g, (sig & low_mask) != 0)
        };
        let total_sticky = sticky || dropped_nonzero;
        let mut final_sig = shifted_sig;
        if new_guard && (total_sticky || (final_sig & 1) == 1) {
            final_sig += 1;
        }
        if final_sig >= (1u64 << (sig_bits - 1)) {
            // Rounded up into smallest normal value.
            let frac = final_sig & ((1u64 << (sig_bits - 1)) - 1);
            return Some((1u64 << (sig_bits - 1)) | frac);
        }
        return Some(final_sig);
    }

    // Normal or overflow to infinity.
    let mut biased_exp = msb_exp.saturating_add(bias);
    if guard && (sticky || (sig & 1) == 1) {
        sig += 1;
        if sig >= (1u64 << sig_bits) {
            sig >>= 1;
            biased_exp = biased_exp.saturating_add(1);
        }
    }
    if biased_exp >= i64::try_from(max_biased_exp).ok()? {
        // Overflow -> +Infinity
        return Some(max_biased_exp << (sig_bits - 1));
    }
    let exp_u64 = u64::try_from(biased_exp).ok()?;
    let frac = sig & ((1u64 << (sig_bits - 1)) - 1);
    Some((exp_u64 << (sig_bits - 1)) | frac)
}

fn parse_signed_hex_exponent(exp_str: &str) -> Option<i64> {
    let (neg, rest) = if let Some(r) = exp_str.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = exp_str.strip_prefix('+') {
        (false, r)
    } else {
        (false, exp_str)
    };
    if rest.is_empty() {
        return None;
    }
    let mut mag: i64 = 0;
    for ch in rest.chars() {
        let d = i64::from(ch.to_digit(10)?);
        mag = mag.saturating_mul(10).saturating_add(d).min(1_000_000_000);
    }
    Some(if neg { -mag } else { mag })
}

fn parse_hex_float_f32(s: &str) -> Option<f32> {
    let bits = parse_hex_float_bits(s, 24, 8, 127)?;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "f32 bit pattern fits in u32"
    )]
    Some(f32::from_bits(bits as u32))
}

fn parse_hex_float_f64(s: &str) -> Option<f64> {
    let bits = parse_hex_float_bits(s, 53, 11, 1023)?;
    Some(f64::from_bits(bits))
}

/// Result of evaluating a JLS §15.29 constant expression, distinguishing
/// non-constant expressions from constant expressions that complete abruptly
/// (e.g. integer division/remainder by zero) so short-circuited branches still
/// fold as valid constant expressions.
#[derive(Clone, Debug)]
enum ConstEval {
    Value(ConstValue),
    Abrupt(ConstType),
    NonConstant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConstType {
    Prim(PrimitiveKind),
    String,
}

impl ConstType {
    const fn is_numeric(self) -> bool {
        matches!(
            self,
            Self::Prim(
                PrimitiveKind::Byte
                    | PrimitiveKind::Short
                    | PrimitiveKind::Char
                    | PrimitiveKind::Int
                    | PrimitiveKind::Long
                    | PrimitiveKind::Float
                    | PrimitiveKind::Double
            )
        )
    }

    const fn is_integral(self) -> bool {
        matches!(
            self,
            Self::Prim(
                PrimitiveKind::Byte
                    | PrimitiveKind::Short
                    | PrimitiveKind::Char
                    | PrimitiveKind::Int
                    | PrimitiveKind::Long
            )
        )
    }
}

impl ConstEval {
    fn const_type(&self) -> Option<ConstType> {
        match self {
            Self::Value(v) => Some(const_value_type(v)),
            Self::Abrupt(t) => Some(*t),
            Self::NonConstant => None,
        }
    }

    fn into_value(self) -> Option<ConstValue> {
        match self {
            Self::Value(v) => Some(v),
            Self::Abrupt(_) | Self::NonConstant => None,
        }
    }
}

const fn const_value_type(cv: &ConstValue) -> ConstType {
    match cv {
        ConstValue::Bool(_) => ConstType::Prim(PrimitiveKind::Boolean),
        ConstValue::Byte(_) => ConstType::Prim(PrimitiveKind::Byte),
        ConstValue::Short(_) => ConstType::Prim(PrimitiveKind::Short),
        ConstValue::Char(_) => ConstType::Prim(PrimitiveKind::Char),
        ConstValue::Int(_) => ConstType::Prim(PrimitiveKind::Int),
        ConstValue::Long(_) => ConstType::Prim(PrimitiveKind::Long),
        ConstValue::Float(_) => ConstType::Prim(PrimitiveKind::Float),
        ConstValue::Double(_) => ConstType::Prim(PrimitiveKind::Double),
        ConstValue::String(_) => ConstType::String,
    }
}

/// Evaluate a compile-time constant expression (JLS §15.29), resolving constant fields via `lookup`.
#[must_use]
pub fn eval_const_expr(
    arena: &AstArena,
    expr_id: ExprId,
    lookup: &dyn Fn(ExprId) -> Option<ConstValue>,
) -> Option<ConstValue> {
    eval_const_expr_inner(arena, expr_id, lookup, false)
}

/// During field resolution visit sibling operands even after an unknown
/// value, so the caller can register all outstanding dependencies at once.
pub(super) fn eval_const_expr_inner(
    arena: &AstArena,
    expr_id: ExprId,
    lookup: &dyn Fn(ExprId) -> Option<ConstValue>,
    collect_dependencies: bool,
) -> Option<ConstValue> {
    eval_const_state(arena, expr_id, lookup, collect_dependencies).into_value()
}

fn eval_const_state(
    arena: &AstArena,
    expr_id: ExprId,
    lookup: &dyn Fn(ExprId) -> Option<ConstValue>,
    collect_dependencies: bool,
) -> ConstEval {
    crate::grow_stack(|| evaluate_operands(arena, expr_id, lookup, collect_dependencies))
}

#[expect(
    clippy::too_many_lines,
    reason = "Evaluates JLS §15.29 constant expressions with short-circuit and abrupt-completion tracking"
)]
fn evaluate_operands(
    arena: &AstArena,
    expr_id: ExprId,
    lookup: &dyn Fn(ExprId) -> Option<ConstValue>,
    collect_dependencies: bool,
) -> ConstEval {
    let eval = |id| eval_const_state(arena, id, lookup, collect_dependencies);
    let expr = arena.expr(expr_id);
    match &expr.kind {
        ExprKind::Literal(lit) => match *lit {
            Literal::Int(v) => ConstEval::Value(ConstValue::Int(v)),
            Literal::Long(v) => ConstEval::Value(ConstValue::Long(v)),
            Literal::Float(bits) => ConstEval::Value(ConstValue::Float(f32::from_bits(bits))),
            Literal::Double(bits) => ConstEval::Value(ConstValue::Double(f64::from_bits(bits))),
            Literal::Char(c) => ConstEval::Value(ConstValue::Char(c)),
            Literal::String(id) => ConstEval::Value(ConstValue::String(arena.string(id).to_vec())),
            Literal::Bool(b) => ConstEval::Value(ConstValue::Bool(b)),
            Literal::NegOnlyIntMin(_)
            | Literal::NegOnlyLongMin(_)
            | Literal::InvalidInt { .. }
            | Literal::InvalidFloat { .. }
            | Literal::Null => ConstEval::NonConstant,
        },
        ExprKind::Paren(inner) => eval(*inner),
        ExprKind::Ident(_) | ExprKind::FieldAccess { .. } => {
            lookup(expr_id).map_or(ConstEval::NonConstant, ConstEval::Value)
        }
        ExprKind::Unary { op, expr: inner } => {
            // Special case for `-2147483648` and `-9223372036854775808L`
            if *op == UnaryOp::Neg {
                match arena.expr(*inner).kind {
                    ExprKind::Literal(Literal::NegOnlyIntMin(_)) => {
                        return ConstEval::Value(ConstValue::Int(i32::MIN));
                    }
                    ExprKind::Literal(Literal::NegOnlyLongMin(_)) => {
                        return ConstEval::Value(ConstValue::Long(i64::MIN));
                    }
                    _ => {}
                }
            }
            match eval(*inner) {
                ConstEval::Value(v) => {
                    eval_const_unary(*op, &v).map_or(ConstEval::NonConstant, ConstEval::Value)
                }
                ConstEval::Abrupt(ct) => eval_abrupt_unary(*op, ct),
                ConstEval::NonConstant => ConstEval::NonConstant,
            }
        }
        ExprKind::Cast { ty, expr: inner } => {
            let v = eval(*inner);
            match (v, ty.as_ref()) {
                (ConstEval::Value(val), TypeRef::Primitive { kind, .. }) => val
                    .cast_to_primitive(*kind)
                    .map_or(ConstEval::NonConstant, ConstEval::Value),
                (ConstEval::Value(val), TypeRef::Named { segments, .. }) => {
                    let name: String = segments
                        .iter()
                        .map(|s| s.name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    if (name == "String" || name == "java.lang.String")
                        && matches!(val, ConstValue::String(_))
                    {
                        ConstEval::Value(val)
                    } else {
                        ConstEval::NonConstant
                    }
                }
                (ConstEval::Abrupt(ct), TypeRef::Primitive { kind, .. }) => {
                    let valid = if *kind == PrimitiveKind::Boolean {
                        ct == ConstType::Prim(PrimitiveKind::Boolean)
                    } else {
                        ct.is_numeric()
                    };
                    if valid {
                        ConstEval::Abrupt(ConstType::Prim(*kind))
                    } else {
                        ConstEval::NonConstant
                    }
                }
                (ConstEval::Abrupt(ConstType::String), TypeRef::Named { segments, .. }) => {
                    let name: String = segments
                        .iter()
                        .map(|s| s.name.name.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    if name == "String" || name == "java.lang.String" {
                        ConstEval::Abrupt(ConstType::String)
                    } else {
                        ConstEval::NonConstant
                    }
                }
                _ => ConstEval::NonConstant,
            }
        }
        ExprKind::Binary {
            op: BinaryOp::Add, ..
        } => eval_add_chain(arena, expr_id, eval, collect_dependencies),
        ExprKind::Binary { op, left, right } => {
            let l = eval(*left);
            if !collect_dependencies && matches!(l, ConstEval::NonConstant) {
                return ConstEval::NonConstant;
            }
            let r = eval(*right);
            eval_binary_state(*op, &l, &r)
        }
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            let c = eval(*cond);
            if !collect_dependencies && matches!(c, ConstEval::NonConstant) {
                return ConstEval::NonConstant;
            }
            let t = eval(*then_expr);
            if !collect_dependencies && matches!(t, ConstEval::NonConstant) {
                return ConstEval::NonConstant;
            }
            let e = eval(*else_expr);
            eval_conditional_state(&c, &t, &e)
        }
        _ => ConstEval::NonConstant,
    }
}

fn eval_abrupt_unary(op: UnaryOp, ct: ConstType) -> ConstEval {
    match op {
        UnaryOp::Plus | UnaryOp::Neg => match ct {
            ConstType::Prim(PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char) => {
                ConstEval::Abrupt(ConstType::Prim(PrimitiveKind::Int))
            }
            ConstType::Prim(
                PrimitiveKind::Int
                | PrimitiveKind::Long
                | PrimitiveKind::Float
                | PrimitiveKind::Double,
            ) => ConstEval::Abrupt(ct),
            _ => ConstEval::NonConstant,
        },
        UnaryOp::BitNot => match ct {
            ConstType::Prim(PrimitiveKind::Long) => {
                ConstEval::Abrupt(ConstType::Prim(PrimitiveKind::Long))
            }
            c if c.is_integral() => ConstEval::Abrupt(ConstType::Prim(PrimitiveKind::Int)),
            _ => ConstEval::NonConstant,
        },
        UnaryOp::LogNot if ct == ConstType::Prim(PrimitiveKind::Boolean) => {
            ConstEval::Abrupt(ConstType::Prim(PrimitiveKind::Boolean))
        }
        _ => ConstEval::NonConstant,
    }
}

fn binary_result_type(op: BinaryOp, lt: ConstType, rt: ConstType) -> Option<ConstType> {
    if op == BinaryOp::Add && (lt == ConstType::String || rt == ConstType::String) {
        return Some(ConstType::String);
    }
    if lt == ConstType::String && rt == ConstType::String {
        return matches!(op, BinaryOp::Eq | BinaryOp::Ne)
            .then_some(ConstType::Prim(PrimitiveKind::Boolean));
    }
    if lt == ConstType::Prim(PrimitiveKind::Boolean)
        && rt == ConstType::Prim(PrimitiveKind::Boolean)
    {
        return matches!(
            op,
            BinaryOp::LogAnd
                | BinaryOp::LogOr
                | BinaryOp::BitAnd
                | BinaryOp::BitOr
                | BinaryOp::BitXor
                | BinaryOp::Eq
                | BinaryOp::Ne
        )
        .then_some(ConstType::Prim(PrimitiveKind::Boolean));
    }
    if matches!(op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr) {
        if !lt.is_integral() || !rt.is_integral() {
            return None;
        }
        return Some(if lt == ConstType::Prim(PrimitiveKind::Long) {
            ConstType::Prim(PrimitiveKind::Long)
        } else {
            ConstType::Prim(PrimitiveKind::Int)
        });
    }
    let (ConstType::Prim(lp), ConstType::Prim(rp)) = (lt, rt) else {
        return None;
    };
    if !lt.is_numeric() || !rt.is_numeric() {
        return None;
    }
    let promoted = crate::types::hierarchy::binary_numeric_promotion(lp, rp);
    match op {
        BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
            Some(ConstType::Prim(promoted))
        }
        BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
            (lt.is_integral() && rt.is_integral()).then_some(ConstType::Prim(promoted))
        }
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge | BinaryOp::Eq | BinaryOp::Ne => {
            Some(ConstType::Prim(PrimitiveKind::Boolean))
        }
        _ => None,
    }
}

fn eval_binary_state(op: BinaryOp, l: &ConstEval, r: &ConstEval) -> ConstEval {
    let (Some(lt), Some(rt)) = (l.const_type(), r.const_type()) else {
        return ConstEval::NonConstant;
    };
    // Short-circuiting `&&` and `||`: an abrupt constant RHS is never evaluated when LHS decides the result.
    if op == BinaryOp::LogAnd
        && lt == ConstType::Prim(PrimitiveKind::Boolean)
        && rt == ConstType::Prim(PrimitiveKind::Boolean)
        && matches!(l, ConstEval::Value(ConstValue::Bool(false)))
    {
        return ConstEval::Value(ConstValue::Bool(false));
    }
    if op == BinaryOp::LogOr
        && lt == ConstType::Prim(PrimitiveKind::Boolean)
        && rt == ConstType::Prim(PrimitiveKind::Boolean)
        && matches!(l, ConstEval::Value(ConstValue::Bool(true)))
    {
        return ConstEval::Value(ConstValue::Bool(true));
    }
    match (l, r) {
        (ConstEval::Value(lv), ConstEval::Value(rv)) => {
            if let Some(val) = eval_const_binary(op, lv, rv) {
                ConstEval::Value(val)
            } else if matches!(op, BinaryOp::Div | BinaryOp::Rem)
                && lt.is_integral()
                && rt.is_integral()
                && rv.as_i64() == Some(0)
            {
                let res_ty = if lt == ConstType::Prim(PrimitiveKind::Long)
                    || rt == ConstType::Prim(PrimitiveKind::Long)
                {
                    ConstType::Prim(PrimitiveKind::Long)
                } else {
                    ConstType::Prim(PrimitiveKind::Int)
                };
                ConstEval::Abrupt(res_ty)
            } else {
                ConstEval::NonConstant
            }
        }
        _ => binary_result_type(op, lt, rt).map_or(ConstEval::NonConstant, ConstEval::Abrupt),
    }
}

fn eval_conditional_state(c: &ConstEval, t: &ConstEval, e: &ConstEval) -> ConstEval {
    let (Some(ct), Some(tt), Some(et)) = (c.const_type(), t.const_type(), e.const_type()) else {
        return ConstEval::NonConstant;
    };
    if ct != ConstType::Prim(PrimitiveKind::Boolean) {
        return ConstEval::NonConstant;
    }
    let result_ty = match (tt, et) {
        (ConstType::Prim(PrimitiveKind::Boolean), ConstType::Prim(PrimitiveKind::Boolean)) => {
            ConstType::Prim(PrimitiveKind::Boolean)
        }
        (ConstType::String, ConstType::String) => ConstType::String,
        (ConstType::Prim(pt), ConstType::Prim(pe)) if tt.is_numeric() && et.is_numeric() => {
            let pk = if pt == pe {
                pt
            } else if matches!(
                (pt, pe),
                (PrimitiveKind::Byte, PrimitiveKind::Short)
                    | (PrimitiveKind::Short, PrimitiveKind::Byte)
            ) {
                PrimitiveKind::Short
            } else if matches!(
                pt,
                PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char
            ) && pe == PrimitiveKind::Int
                && let ConstEval::Value(ev) = e
                && ev.as_i32().is_some_and(|v| int_fits_in(pt, v))
            {
                pt
            } else if matches!(
                pe,
                PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Char
            ) && pt == PrimitiveKind::Int
                && let ConstEval::Value(tv) = t
                && tv.as_i32().is_some_and(|v| int_fits_in(pe, v))
            {
                pe
            } else {
                crate::types::hierarchy::binary_numeric_promotion(pt, pe)
            };
            ConstType::Prim(pk)
        }
        _ => return ConstEval::NonConstant,
    };
    let ConstEval::Value(ConstValue::Bool(cond_val)) = c else {
        return ConstEval::Abrupt(result_ty);
    };
    let chosen = if *cond_val { t } else { e };
    match chosen {
        ConstEval::Value(val) => match result_ty {
            ConstType::Prim(PrimitiveKind::Boolean) | ConstType::String => {
                ConstEval::Value(val.clone())
            }
            ConstType::Prim(pk) => val
                .cast_to_primitive(pk)
                .map_or(ConstEval::NonConstant, ConstEval::Value),
        },
        ConstEval::Abrupt(_) => ConstEval::Abrupt(result_ty),
        ConstEval::NonConstant => ConstEval::NonConstant,
    }
}

// Flatten left-deep `+` chains so large constant string concatenations
// (e.g. JDK charset/collation tables) run in linear time and constant stack space.
fn eval_add_chain(
    arena: &AstArena,
    mut current: ExprId,
    eval: impl Fn(ExprId) -> ConstEval,
    collect_dependencies: bool,
) -> ConstEval {
    let mut terms = Vec::new();
    while let ExprKind::Binary {
        op: BinaryOp::Add,
        left,
        right,
    } = &arena.expr(current).kind
    {
        terms.push(*right);
        current = *left;
    }
    let mut acc = eval(current);
    for term in terms.into_iter().rev() {
        if !collect_dependencies && matches!(acc, ConstEval::NonConstant) {
            return ConstEval::NonConstant;
        }
        let rhs = eval(term);
        acc = match (acc, rhs) {
            (ConstEval::Value(lv), ConstEval::Value(rv)) => {
                eval_const_binary_owned(BinaryOp::Add, lv, rv)
                    .map_or(ConstEval::NonConstant, ConstEval::Value)
            }
            (lhs_state, rhs_state) => {
                if let (Some(lt), Some(rt)) = (lhs_state.const_type(), rhs_state.const_type()) {
                    binary_result_type(BinaryOp::Add, lt, rt)
                        .map_or(ConstEval::NonConstant, ConstEval::Abrupt)
                } else {
                    ConstEval::NonConstant
                }
            }
        };
    }
    acc
}

fn int_fits_in(pk: PrimitiveKind, v: i32) -> bool {
    match pk {
        PrimitiveKind::Byte => i8::try_from(v).is_ok(),
        PrimitiveKind::Short => i16::try_from(v).is_ok(),
        PrimitiveKind::Char => u16::try_from(v).is_ok(),
        _ => false,
    }
}

/// Evaluate a unary compile-time constant operator on an already-evaluated operand.
#[must_use]
pub fn eval_const_unary(op: UnaryOp, v: &ConstValue) -> Option<ConstValue> {
    match op {
        UnaryOp::Plus => match v {
            ConstValue::Byte(x) => Some(ConstValue::Int(i32::from(*x))),
            ConstValue::Short(x) => Some(ConstValue::Int(i32::from(*x))),
            ConstValue::Char(x) => Some(ConstValue::Int(i32::from(*x))),
            ConstValue::Int(_)
            | ConstValue::Long(_)
            | ConstValue::Float(_)
            | ConstValue::Double(_) => Some(v.clone()),
            _ => None,
        },
        UnaryOp::Neg => match v {
            ConstValue::Byte(x) => Some(ConstValue::Int(-i32::from(*x))),
            ConstValue::Short(x) => Some(ConstValue::Int(-i32::from(*x))),
            ConstValue::Char(x) => Some(ConstValue::Int(-i32::from(*x))),
            ConstValue::Int(x) => Some(ConstValue::Int(x.wrapping_neg())),
            ConstValue::Long(x) => Some(ConstValue::Long(x.wrapping_neg())),
            ConstValue::Float(x) => Some(ConstValue::Float(-*x)),
            ConstValue::Double(x) => Some(ConstValue::Double(-*x)),
            _ => None,
        },
        UnaryOp::BitNot => match v {
            ConstValue::Long(x) => Some(ConstValue::Long(!*x)),
            other => other.as_i32().map(|x| ConstValue::Int(!x)),
        },
        UnaryOp::LogNot => match v {
            ConstValue::Bool(b) => Some(ConstValue::Bool(!*b)),
            _ => None,
        },
        _ => None,
    }
}

/// Evaluate a binary compile-time constant operator taking ownership of both operands so
/// `String + ...` appends directly into the left buffer in amortized `O(1)`.
#[must_use]
pub fn eval_const_binary_owned(op: BinaryOp, l: ConstValue, r: ConstValue) -> Option<ConstValue> {
    if op == BinaryOp::Add {
        match (l, r) {
            (ConstValue::String(mut ls), ConstValue::String(rs)) => {
                ls.extend(rs);
                return Some(ConstValue::String(ls));
            }
            (ConstValue::String(mut ls), other) => {
                ls.extend(other.string_units());
                return Some(ConstValue::String(ls));
            }
            (other, ConstValue::String(rs)) => {
                let mut ls = other.string_units();
                ls.extend(rs);
                return Some(ConstValue::String(ls));
            }
            (l_val, r_val) => return eval_const_binary(op, &l_val, &r_val),
        }
    }
    eval_const_binary(op, &l, &r)
}

/// Evaluate a binary compile-time constant operator on two already-evaluated operands (JLS §15.29).
#[must_use]
#[expect(
    clippy::too_many_lines,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::float_cmp,
    reason = "exact Java JLS §15.29 constant arithmetic semantics"
)]
pub fn eval_const_binary(op: BinaryOp, l: &ConstValue, r: &ConstValue) -> Option<ConstValue> {
    // String concatenation
    if op == BinaryOp::Add
        && (matches!(l, ConstValue::String(_)) || matches!(r, ConstValue::String(_)))
    {
        let mut units = l.string_units();
        units.extend(r.string_units());
        return Some(ConstValue::String(units));
    }
    if let (ConstValue::String(a), ConstValue::String(b)) = (l, r) {
        return match op {
            BinaryOp::Eq => Some(ConstValue::Bool(a == b)),
            BinaryOp::Ne => Some(ConstValue::Bool(a != b)),
            _ => None,
        };
    }
    if let (ConstValue::Bool(a), ConstValue::Bool(b)) = (l, r) {
        return match op {
            BinaryOp::LogAnd | BinaryOp::BitAnd => Some(ConstValue::Bool(*a && *b)),
            BinaryOp::LogOr | BinaryOp::BitOr => Some(ConstValue::Bool(*a || *b)),
            BinaryOp::BitXor => Some(ConstValue::Bool(*a ^ *b)),
            BinaryOp::Eq => Some(ConstValue::Bool(*a == *b)),
            BinaryOp::Ne => Some(ConstValue::Bool(*a != *b)),
            _ => None,
        };
    }
    // Shifts (only LHS determines result type!)
    if matches!(op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr) {
        let rhs = r.as_i64()?;
        return if let ConstValue::Long(lv) = l {
            let s = (rhs & 0x3F) as u32;
            Some(ConstValue::Long(match op {
                BinaryOp::Shl => lv.wrapping_shl(s),
                BinaryOp::Shr => lv.wrapping_shr(s),
                BinaryOp::Ushr => ((*lv as u64).wrapping_shr(s)) as i64,
                _ => return None,
            }))
        } else {
            let lv = l.as_i32()?;
            let s = (rhs & 0x1F) as u32;
            Some(ConstValue::Int(match op {
                BinaryOp::Shl => lv.wrapping_shl(s),
                BinaryOp::Shr => lv.wrapping_shr(s),
                BinaryOp::Ushr => ((lv as u32).wrapping_shr(s)) as i32,
                _ => return None,
            }))
        };
    }
    // Double promotion
    if matches!(l, ConstValue::Double(_)) || matches!(r, ConstValue::Double(_)) {
        let a = l.as_f64()?;
        let b = r.as_f64()?;
        return match op {
            BinaryOp::Add => Some(ConstValue::Double(a + b)),
            BinaryOp::Sub => Some(ConstValue::Double(a - b)),
            BinaryOp::Mul => Some(ConstValue::Double(a * b)),
            BinaryOp::Div => Some(ConstValue::Double(a / b)),
            BinaryOp::Rem => Some(ConstValue::Double(a % b)),
            BinaryOp::Lt => Some(ConstValue::Bool(a < b)),
            BinaryOp::Le => Some(ConstValue::Bool(a <= b)),
            BinaryOp::Gt => Some(ConstValue::Bool(a > b)),
            BinaryOp::Ge => Some(ConstValue::Bool(a >= b)),
            BinaryOp::Eq => Some(ConstValue::Bool(a == b)),
            BinaryOp::Ne => Some(ConstValue::Bool(a != b)),
            _ => None,
        };
    }
    // Float promotion
    if matches!(l, ConstValue::Float(_)) || matches!(r, ConstValue::Float(_)) {
        let ConstValue::Float(a) = l.cast_to_primitive(PrimitiveKind::Float)? else {
            return None;
        };
        let ConstValue::Float(b) = r.cast_to_primitive(PrimitiveKind::Float)? else {
            return None;
        };
        return match op {
            BinaryOp::Add => Some(ConstValue::Float(a + b)),
            BinaryOp::Sub => Some(ConstValue::Float(a - b)),
            BinaryOp::Mul => Some(ConstValue::Float(a * b)),
            BinaryOp::Div => Some(ConstValue::Float(a / b)),
            BinaryOp::Rem => Some(ConstValue::Float(a % b)),
            BinaryOp::Lt => Some(ConstValue::Bool(a < b)),
            BinaryOp::Le => Some(ConstValue::Bool(a <= b)),
            BinaryOp::Gt => Some(ConstValue::Bool(a > b)),
            BinaryOp::Ge => Some(ConstValue::Bool(a >= b)),
            BinaryOp::Eq => Some(ConstValue::Bool(a == b)),
            BinaryOp::Ne => Some(ConstValue::Bool(a != b)),
            _ => None,
        };
    }
    // Long promotion
    if matches!(l, ConstValue::Long(_)) || matches!(r, ConstValue::Long(_)) {
        let a = l.as_i64()?;
        let b = r.as_i64()?;
        return match op {
            BinaryOp::Add => Some(ConstValue::Long(a.wrapping_add(b))),
            BinaryOp::Sub => Some(ConstValue::Long(a.wrapping_sub(b))),
            BinaryOp::Mul => Some(ConstValue::Long(a.wrapping_mul(b))),
            BinaryOp::Div => (b != 0).then(|| ConstValue::Long(a.wrapping_div(b))),
            BinaryOp::Rem => (b != 0).then(|| ConstValue::Long(a.wrapping_rem(b))),
            BinaryOp::BitAnd => Some(ConstValue::Long(a & b)),
            BinaryOp::BitOr => Some(ConstValue::Long(a | b)),
            BinaryOp::BitXor => Some(ConstValue::Long(a ^ b)),
            BinaryOp::Lt => Some(ConstValue::Bool(a < b)),
            BinaryOp::Le => Some(ConstValue::Bool(a <= b)),
            BinaryOp::Gt => Some(ConstValue::Bool(a > b)),
            BinaryOp::Ge => Some(ConstValue::Bool(a >= b)),
            BinaryOp::Eq => Some(ConstValue::Bool(a == b)),
            BinaryOp::Ne => Some(ConstValue::Bool(a != b)),
            _ => None,
        };
    }
    // Int promotion
    let a = l.as_i32()?;
    let b = r.as_i32()?;
    match op {
        BinaryOp::Add => Some(ConstValue::Int(a.wrapping_add(b))),
        BinaryOp::Sub => Some(ConstValue::Int(a.wrapping_sub(b))),
        BinaryOp::Mul => Some(ConstValue::Int(a.wrapping_mul(b))),
        BinaryOp::Div => (b != 0).then(|| ConstValue::Int(a.wrapping_div(b))),
        BinaryOp::Rem => (b != 0).then(|| ConstValue::Int(a.wrapping_rem(b))),
        BinaryOp::BitAnd => Some(ConstValue::Int(a & b)),
        BinaryOp::BitOr => Some(ConstValue::Int(a | b)),
        BinaryOp::BitXor => Some(ConstValue::Int(a ^ b)),
        BinaryOp::Lt => Some(ConstValue::Bool(a < b)),
        BinaryOp::Le => Some(ConstValue::Bool(a <= b)),
        BinaryOp::Gt => Some(ConstValue::Bool(a > b)),
        BinaryOp::Ge => Some(ConstValue::Bool(a >= b)),
        BinaryOp::Eq => Some(ConstValue::Bool(a == b)),
        BinaryOp::Ne => Some(ConstValue::Bool(a != b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises constant evaluation edge cases in one unit test"
    )]
    fn const_eval_casting_binary_and_abrupt_helpers() {
        // cast_to_primitive to Boolean returns None for numeric values
        assert!(
            ConstValue::Float(1.0)
                .cast_to_primitive(PrimitiveKind::Boolean)
                .is_none()
        );
        assert!(
            ConstValue::Double(1.0)
                .cast_to_primitive(PrimitiveKind::Boolean)
                .is_none()
        );
        assert!(
            ConstValue::Int(1)
                .cast_to_primitive(PrimitiveKind::Boolean)
                .is_none()
        );

        // int_fits_in fallback for non-sub-int
        assert!(!int_fits_in(PrimitiveKind::Long, 1));

        // eval_const_unary / eval_const_binary invalid op arms & string concat
        assert!(eval_const_unary(UnaryOp::Neg, &ConstValue::Bool(true)).is_none());
        assert!(
            eval_const_binary(
                BinaryOp::Add,
                &ConstValue::Bool(true),
                &ConstValue::Bool(false)
            )
            .is_none()
        );
        assert!(
            eval_const_binary(
                BinaryOp::BitXor,
                &ConstValue::Float(1.0),
                &ConstValue::Float(2.0)
            )
            .is_none()
        );
        assert!(
            eval_const_binary(
                BinaryOp::BitXor,
                &ConstValue::Double(1.0),
                &ConstValue::Double(2.0)
            )
            .is_none()
        );
        assert!(
            eval_const_binary(BinaryOp::LogAnd, &ConstValue::Long(1), &ConstValue::Long(2))
                .is_none()
        );
        assert!(
            eval_const_binary(BinaryOp::LogAnd, &ConstValue::Int(1), &ConstValue::Int(2)).is_none()
        );
        assert_eq!(
            eval_const_binary(
                BinaryOp::Add,
                &ConstValue::String("a".encode_utf16().collect()),
                &ConstValue::Int(1)
            ),
            Some(ConstValue::String("a1".encode_utf16().collect()))
        );

        // eval_abrupt_unary & binary_result_type edge cases
        assert!(matches!(
            eval_abrupt_unary(UnaryOp::Plus, ConstType::Prim(PrimitiveKind::Byte)),
            ConstEval::Abrupt(ConstType::Prim(PrimitiveKind::Int))
        ));
        assert!(matches!(
            eval_abrupt_unary(UnaryOp::Neg, ConstType::Prim(PrimitiveKind::Boolean)),
            ConstEval::NonConstant
        ));
        assert!(matches!(
            eval_abrupt_unary(UnaryOp::BitNot, ConstType::String),
            ConstEval::NonConstant
        ));
        assert!(matches!(
            eval_abrupt_unary(UnaryOp::PreInc, ConstType::Prim(PrimitiveKind::Int)),
            ConstEval::NonConstant
        ));
        assert!(
            binary_result_type(
                BinaryOp::Shl,
                ConstType::Prim(PrimitiveKind::Float),
                ConstType::Prim(PrimitiveKind::Int)
            )
            .is_none()
        );
        assert!(
            binary_result_type(
                BinaryOp::Sub,
                ConstType::String,
                ConstType::Prim(PrimitiveKind::Int)
            )
            .is_none()
        );
        assert!(
            binary_result_type(
                BinaryOp::Sub,
                ConstType::Prim(PrimitiveKind::Boolean),
                ConstType::Prim(PrimitiveKind::Int)
            )
            .is_none()
        );
        assert!(
            binary_result_type(
                BinaryOp::LogAnd,
                ConstType::Prim(PrimitiveKind::Int),
                ConstType::Prim(PrimitiveKind::Int)
            )
            .is_none()
        );

        // Malformed float literals
        assert!(parse_float_or_double("0xNOTHEX", true).is_err());
        assert!(parse_float_or_double("not_a_float", true).is_err());
        assert!(parse_int_literal("99999999999999999999999999", false).is_err());
        assert!(parse_long_literal("99999999999999999999999999", false).is_err());
    }
}
