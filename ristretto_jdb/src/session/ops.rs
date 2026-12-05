//! Java primitive coercion and unary/binary operator evaluation helpers for expression evaluation.

use crate::error::{Error, Result};
use crate::expr::{BinaryOp, UnaryOp};
use crate::protocol::{Tag, TaggedValue};
use std::ops::{Add, Div, Mul, Rem, Sub};

pub(super) fn coerce_arguments(args: &[TaggedValue], expected: &[Tag]) -> Option<Vec<TaggedValue>> {
    let mut out = Vec::with_capacity(args.len());
    for (arg, &tag) in args.iter().zip(expected) {
        out.push(coerce_value(arg, tag)?);
    }
    Some(out)
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "Java primitive narrowing/widening coercions match JLS semantics"
)]
pub(super) fn coerce_value(value: &TaggedValue, target: Tag) -> Option<TaggedValue> {
    if value.tag() == target {
        return Some(*value);
    }
    if target.is_reference() && value.tag().is_reference() {
        return Some(*value);
    }
    match (value, target) {
        (TaggedValue::Int(v), Tag::Byte) => Some(TaggedValue::Byte(*v as i8)),
        (TaggedValue::Int(v), Tag::Short) => Some(TaggedValue::Short(*v as i16)),
        (TaggedValue::Int(v), Tag::Char) => Some(TaggedValue::Char(*v as u16)),
        (TaggedValue::Int(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Int(v), Tag::Float) => Some(TaggedValue::Float(*v as f32)),
        (TaggedValue::Int(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Byte(v), Tag::Short) => Some(TaggedValue::Short(i16::from(*v))),
        (TaggedValue::Byte(v), Tag::Int) => Some(TaggedValue::Int(i32::from(*v))),
        (TaggedValue::Byte(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Byte(v), Tag::Float) => Some(TaggedValue::Float(f32::from(*v))),
        (TaggedValue::Byte(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Short(v), Tag::Int) => Some(TaggedValue::Int(i32::from(*v))),
        (TaggedValue::Short(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Short(v), Tag::Float) => Some(TaggedValue::Float(f32::from(*v))),
        (TaggedValue::Short(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Char(v), Tag::Int) => Some(TaggedValue::Int(i32::from(*v))),
        (TaggedValue::Char(v), Tag::Long) => Some(TaggedValue::Long(i64::from(*v))),
        (TaggedValue::Char(v), Tag::Float) => Some(TaggedValue::Float(f32::from(*v))),
        (TaggedValue::Char(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Long(v), Tag::Float) => Some(TaggedValue::Float(*v as f32)),
        (TaggedValue::Long(v), Tag::Double) => Some(TaggedValue::Double(*v as f64)),
        (TaggedValue::Float(v), Tag::Double) => Some(TaggedValue::Double(f64::from(*v))),
        (TaggedValue::Double(v), Tag::Float) => Some(TaggedValue::Float(*v as f32)),
        _ => None,
    }
}

pub(super) fn value_to_i32(val: &TaggedValue) -> Result<i32> {
    match *val {
        TaggedValue::Byte(v) => Ok(i32::from(v)),
        TaggedValue::Short(v) => Ok(i32::from(v)),
        TaggedValue::Char(v) => Ok(i32::from(v)),
        TaggedValue::Int(v) => Ok(v),
        _ => Err(Error::Evaluation(format!(
            "expected integer value, got {:?}",
            val.tag()
        ))),
    }
}

pub(super) fn value_to_bool(val: &TaggedValue) -> Result<bool> {
    match *val {
        TaggedValue::Boolean(b) => Ok(b),
        _ => Err(Error::Evaluation(format!(
            "expected boolean value, got {:?}",
            val.tag()
        ))),
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Numeric {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
}

impl Numeric {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "Java conversion to float rounds to binary32"
    )]
    pub(super) fn as_f32(self) -> f32 {
        match self {
            Self::Int(v) => v as f32,
            Self::Long(v) => v as f32,
            Self::Float(v) => v,
            Self::Double(v) => v as f32,
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Java numeric promotion to double"
    )]
    pub(super) fn as_f64(self) -> f64 {
        match self {
            Self::Int(v) => f64::from(v),
            Self::Long(v) => v as f64,
            Self::Float(v) => f64::from(v),
            Self::Double(v) => v,
        }
    }

    pub(super) fn as_i64(self) -> i64 {
        match self {
            Self::Int(v) => i64::from(v),
            Self::Long(v) => v,
            Self::Float(_) | Self::Double(_) => 0,
        }
    }
}

pub(super) fn to_numeric(val: &TaggedValue) -> Result<Numeric> {
    match *val {
        TaggedValue::Byte(v) => Ok(Numeric::Int(i32::from(v))),
        TaggedValue::Short(v) => Ok(Numeric::Int(i32::from(v))),
        TaggedValue::Char(v) => Ok(Numeric::Int(i32::from(v))),
        TaggedValue::Int(v) => Ok(Numeric::Int(v)),
        TaggedValue::Long(v) => Ok(Numeric::Long(v)),
        TaggedValue::Float(v) => Ok(Numeric::Float(v)),
        TaggedValue::Double(v) => Ok(Numeric::Double(v)),
        _ => Err(Error::Evaluation(format!(
            "expected numeric operand, got {:?}",
            val.tag()
        ))),
    }
}

pub(super) fn eval_unary(op: UnaryOp, val: &TaggedValue) -> Result<TaggedValue> {
    match op {
        UnaryOp::Not => Ok(TaggedValue::Boolean(!value_to_bool(val)?)),
        UnaryOp::BitNot => match to_numeric(val)? {
            Numeric::Int(v) => Ok(TaggedValue::Int(!v)),
            Numeric::Long(v) => Ok(TaggedValue::Long(!v)),
            Numeric::Float(_) | Numeric::Double(_) => Err(Error::Evaluation(
                "bitwise complement requires integral operand".to_string(),
            )),
        },
        UnaryOp::Pos => match to_numeric(val)? {
            Numeric::Int(v) => Ok(TaggedValue::Int(v)),
            Numeric::Long(v) => Ok(TaggedValue::Long(v)),
            Numeric::Float(v) => Ok(TaggedValue::Float(v)),
            Numeric::Double(v) => Ok(TaggedValue::Double(v)),
        },
        UnaryOp::Neg => match to_numeric(val)? {
            Numeric::Int(v) => Ok(TaggedValue::Int(v.wrapping_neg())),
            Numeric::Long(v) => Ok(TaggedValue::Long(v.wrapping_neg())),
            Numeric::Float(v) => Ok(TaggedValue::Float(-v)),
            Numeric::Double(v) => Ok(TaggedValue::Double(-v)),
        },
    }
}

#[expect(
    clippy::cast_sign_loss,
    reason = "Java shift counts mask low 5 bits per JLS"
)]
pub(super) fn eval_int_binary(op: BinaryOp, a: i32, b: i32) -> Result<TaggedValue> {
    let shift = (b & 0x1f) as u32;
    Ok(match op {
        BinaryOp::Add => TaggedValue::Int(a.wrapping_add(b)),
        BinaryOp::Sub => TaggedValue::Int(a.wrapping_sub(b)),
        BinaryOp::Mul => TaggedValue::Int(a.wrapping_mul(b)),
        BinaryOp::Div => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Int(a.wrapping_div(b))
        }
        BinaryOp::Rem => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Int(a.wrapping_rem(b))
        }
        BinaryOp::Shl => TaggedValue::Int(a.wrapping_shl(shift)),
        BinaryOp::Shr => TaggedValue::Int(a.wrapping_shr(shift)),
        BinaryOp::UShr => {
            let u = u32::from_be_bytes(a.to_be_bytes()).wrapping_shr(shift);
            TaggedValue::Int(i32::from_be_bytes(u.to_be_bytes()))
        }
        BinaryOp::BitAnd => TaggedValue::Int(a & b),
        BinaryOp::BitXor => TaggedValue::Int(a ^ b),
        BinaryOp::BitOr => TaggedValue::Int(a | b),
        BinaryOp::Lt => TaggedValue::Boolean(a < b),
        BinaryOp::Le => TaggedValue::Boolean(a <= b),
        BinaryOp::Gt => TaggedValue::Boolean(a > b),
        BinaryOp::Ge => TaggedValue::Boolean(a >= b),
        BinaryOp::Eq => TaggedValue::Boolean(a == b),
        BinaryOp::Ne => TaggedValue::Boolean(a != b),
        BinaryOp::And | BinaryOp::Or => {
            return Err(Error::Evaluation(
                "logical operator requires boolean operands".to_string(),
            ));
        }
    })
}

#[expect(
    clippy::cast_sign_loss,
    reason = "Java long shift counts mask low 6 bits per JLS"
)]
pub(super) fn eval_long_binary(op: BinaryOp, a: i64, b: i64) -> Result<TaggedValue> {
    let shift = (b & 0x3f) as u32;
    Ok(match op {
        BinaryOp::Add => TaggedValue::Long(a.wrapping_add(b)),
        BinaryOp::Sub => TaggedValue::Long(a.wrapping_sub(b)),
        BinaryOp::Mul => TaggedValue::Long(a.wrapping_mul(b)),
        BinaryOp::Div => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Long(a.wrapping_div(b))
        }
        BinaryOp::Rem => {
            if b == 0 {
                return Err(Error::Evaluation(
                    "ArithmeticException: / by zero".to_string(),
                ));
            }
            TaggedValue::Long(a.wrapping_rem(b))
        }
        BinaryOp::Shl => TaggedValue::Long(a.wrapping_shl(shift)),
        BinaryOp::Shr => TaggedValue::Long(a.wrapping_shr(shift)),
        BinaryOp::UShr => {
            let u = u64::from_be_bytes(a.to_be_bytes()).wrapping_shr(shift);
            TaggedValue::Long(i64::from_be_bytes(u.to_be_bytes()))
        }
        BinaryOp::BitAnd => TaggedValue::Long(a & b),
        BinaryOp::BitXor => TaggedValue::Long(a ^ b),
        BinaryOp::BitOr => TaggedValue::Long(a | b),
        BinaryOp::Lt => TaggedValue::Boolean(a < b),
        BinaryOp::Le => TaggedValue::Boolean(a <= b),
        BinaryOp::Gt => TaggedValue::Boolean(a > b),
        BinaryOp::Ge => TaggedValue::Boolean(a >= b),
        BinaryOp::Eq => TaggedValue::Boolean(a == b),
        BinaryOp::Ne => TaggedValue::Boolean(a != b),
        BinaryOp::And | BinaryOp::Or => {
            return Err(Error::Evaluation(
                "logical operator requires boolean operands".to_string(),
            ));
        }
    })
}

pub(super) fn eval_float_binary<F>(
    op: BinaryOp,
    a: F,
    b: F,
    wrap: impl FnOnce(F) -> TaggedValue,
) -> Result<TaggedValue>
where
    F: PartialOrd
        + Add<Output = F>
        + Sub<Output = F>
        + Mul<Output = F>
        + Div<Output = F>
        + Rem<Output = F>,
{
    Ok(match op {
        BinaryOp::Add => wrap(a + b),
        BinaryOp::Sub => wrap(a - b),
        BinaryOp::Mul => wrap(a * b),
        BinaryOp::Div => wrap(a / b),
        BinaryOp::Rem => wrap(a % b),
        BinaryOp::Lt => TaggedValue::Boolean(a < b),
        BinaryOp::Le => TaggedValue::Boolean(a <= b),
        BinaryOp::Gt => TaggedValue::Boolean(a > b),
        BinaryOp::Ge => TaggedValue::Boolean(a >= b),
        BinaryOp::Eq => TaggedValue::Boolean(a == b),
        BinaryOp::Ne => TaggedValue::Boolean(a != b),
        _ => {
            return Err(Error::Evaluation(format!(
                "operator {op:?} is not valid for floating-point operands"
            )));
        }
    })
}
