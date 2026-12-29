//! Lightweight static constant evaluator for `<clinit>`-initialized `serialVersionUID` fields.
//!
//! In Java, a `static final long serialVersionUID` field initialized by a non-constant expression
//! (for example, inside a `static { ... }` block or via `Long.valueOf(...)` or a static helper)
//! has no `ConstantValue` attribute and is instead assigned via `putstatic` inside `<clinit>`.
//! This module statically folds straight-line constant expressions in `<clinit>` without executing
//! arbitrary code.

use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{CLASS_INITIALIZER_NAME, ClassFile, Constant};

const MAX_HELPER_DEPTH: usize = 4;
const MAX_STEPS: usize = 256;

#[derive(Clone, Debug)]
enum Value {
    Int(i32),
    Long(i64),
    String(String),
    Unknown,
}

impl Value {
    fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Long(v) => Some(*v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Attempts to statically evaluate the value assigned to `serialVersionUID` in `<clinit>`.
///
/// Returns `Some(value)` if `<clinit>` unambiguously stores a statically foldable constant into
/// `this_class.serialVersionUID`, or `None` if no such constant store can be proven.
pub(crate) fn evaluate_clinit_serial_version_uid(
    class_file: &ClassFile<'_>,
    field_descriptor: &[u8],
) -> Option<i64> {
    let this_class_name = class_file.class_name().ok()?;
    let clinit = class_file.methods.iter().find(|method| {
        class_file
            .constant_pool
            .try_get_utf8(method.name_index)
            .is_ok_and(|name| name.as_bytes() == CLASS_INITIALIZER_NAME.as_bytes())
            && class_file
                .constant_pool
                .try_get_utf8(method.descriptor_index)
                .is_ok_and(|desc| desc.as_bytes() == b"()V")
    })?;

    let code = find_code(&clinit.attributes)?;
    let mut stack: Vec<Value> = Vec::new();
    let mut locals: Vec<Value> = Vec::new();
    let mut assigned: Option<i64> = None;

    for instruction in code.iter().take(MAX_STEPS) {
        match instruction {
            Instruction::Putstatic(index) => {
                let value = stack.pop().unwrap_or(Value::Unknown);
                if is_target_serial_version_uid(
                    class_file,
                    this_class_name.as_bytes(),
                    *index,
                    field_descriptor,
                ) {
                    let widened = widen_value_for_descriptor(&value, field_descriptor)?;
                    assigned = Some(widened);
                }
            }
            Instruction::Return => return assigned,
            _ => {
                if !step_common(class_file, instruction, &mut stack, &mut locals, 0) {
                    return assigned;
                }
            }
        }
    }

    assigned
}

fn find_code(attributes: &[Attribute]) -> Option<&[Instruction]> {
    for attr in attributes {
        if let Attribute::Code { code, .. } = attr {
            return Some(code.as_slice());
        }
    }
    None
}

fn is_target_serial_version_uid(
    class_file: &ClassFile<'_>,
    this_class_bytes: &[u8],
    field_ref_index: u16,
    expected_descriptor: &[u8],
) -> bool {
    let Ok((class_index, nat_index)) = class_file.constant_pool.try_get_field_ref(field_ref_index)
    else {
        return false;
    };
    let Ok(owner) = class_file.constant_pool.try_get_class(*class_index) else {
        return false;
    };
    if owner.as_bytes() != this_class_bytes {
        return false;
    }
    let Ok((name_index, desc_index)) = class_file.constant_pool.try_get_name_and_type(*nat_index)
    else {
        return false;
    };
    let Ok(name) = class_file.constant_pool.try_get_utf8(*name_index) else {
        return false;
    };
    let Ok(desc) = class_file.constant_pool.try_get_utf8(*desc_index) else {
        return false;
    };
    name.as_bytes() == b"serialVersionUID" && desc.as_bytes() == expected_descriptor
}

fn widen_value_for_descriptor(value: &Value, descriptor: &[u8]) -> Option<i64> {
    match descriptor {
        b"J" => value.as_i64(),
        b"I" => value.as_i32().map(i64::from),
        b"S" => value.as_i32().map(|v| i64::from(trunc_i16(v))),
        b"B" => value.as_i32().map(|v| i64::from(trunc_i8(v))),
        b"C" => value.as_i32().map(|v| i64::from(v & 0xFFFF)),
        _ => None,
    }
}

fn trunc_i8(value: i32) -> i8 {
    let [low, ..] = value.to_le_bytes();
    i8::from_le_bytes([low])
}

fn trunc_i16(value: i32) -> i16 {
    let [b0, b1, ..] = value.to_le_bytes();
    i16::from_le_bytes([b0, b1])
}

fn eval_helper_method(
    class_file: &ClassFile<'_>,
    name: &[u8],
    descriptor: &[u8],
    depth: usize,
) -> Option<Value> {
    if depth >= MAX_HELPER_DEPTH {
        return None;
    }
    let method = class_file.methods.iter().find(|m| {
        m.access_flags
            .contains(ristretto_classfile::MethodAccessFlags::STATIC)
            && class_file
                .constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n.as_bytes() == name)
            && class_file
                .constant_pool
                .try_get_utf8(m.descriptor_index)
                .is_ok_and(|d| d.as_bytes() == descriptor)
    })?;

    let code = find_code(&method.attributes)?;
    let mut stack: Vec<Value> = Vec::new();
    let mut locals: Vec<Value> = Vec::new();

    for instruction in code.iter().take(MAX_STEPS) {
        match instruction {
            Instruction::Lreturn => {
                return stack.pop().filter(|v| matches!(v, Value::Long(_)));
            }
            Instruction::Ireturn => {
                return stack.pop().filter(|v| matches!(v, Value::Int(_)));
            }
            Instruction::Areturn => {
                return stack
                    .pop()
                    .filter(|v| matches!(v, Value::Long(_) | Value::Int(_) | Value::String(_)));
            }
            Instruction::Return => return None,
            _ => {
                if !step_common(class_file, instruction, &mut stack, &mut locals, depth + 1) {
                    return None;
                }
            }
        }
    }
    None
}

#[expect(
    clippy::too_many_lines,
    reason = "straight-line JVM bytecode constant-folding dispatch table"
)]
fn step_common(
    class_file: &ClassFile<'_>,
    instruction: &Instruction,
    stack: &mut Vec<Value>,
    locals: &mut Vec<Value>,
    depth: usize,
) -> bool {
    match instruction {
        Instruction::Nop => true,
        Instruction::Iconst_m1 => {
            stack.push(Value::Int(-1));
            true
        }
        Instruction::Iconst_0 => {
            stack.push(Value::Int(0));
            true
        }
        Instruction::Iconst_1 => {
            stack.push(Value::Int(1));
            true
        }
        Instruction::Iconst_2 => {
            stack.push(Value::Int(2));
            true
        }
        Instruction::Iconst_3 => {
            stack.push(Value::Int(3));
            true
        }
        Instruction::Iconst_4 => {
            stack.push(Value::Int(4));
            true
        }
        Instruction::Iconst_5 => {
            stack.push(Value::Int(5));
            true
        }
        Instruction::Lconst_0 => {
            stack.push(Value::Long(0));
            true
        }
        Instruction::Lconst_1 => {
            stack.push(Value::Long(1));
            true
        }
        Instruction::Bipush(v) => {
            stack.push(Value::Int(i32::from(*v)));
            true
        }
        Instruction::Sipush(v) => {
            stack.push(Value::Int(i32::from(*v)));
            true
        }
        Instruction::Ldc(idx) => {
            stack.push(load_constant(class_file, u16::from(*idx)));
            true
        }
        Instruction::Ldc_w(idx) | Instruction::Ldc2_w(idx) => {
            stack.push(load_constant(class_file, *idx));
            true
        }
        Instruction::Iload_0 | Instruction::Lload_0 | Instruction::Aload_0 => {
            stack.push(get_local(locals, 0));
            true
        }
        Instruction::Iload_1 | Instruction::Lload_1 | Instruction::Aload_1 => {
            stack.push(get_local(locals, 1));
            true
        }
        Instruction::Iload_2 | Instruction::Lload_2 | Instruction::Aload_2 => {
            stack.push(get_local(locals, 2));
            true
        }
        Instruction::Iload_3 | Instruction::Lload_3 | Instruction::Aload_3 => {
            stack.push(get_local(locals, 3));
            true
        }
        Instruction::Iload(i) | Instruction::Lload(i) | Instruction::Aload(i) => {
            stack.push(get_local(locals, usize::from(*i)));
            true
        }
        Instruction::Iload_w(i) | Instruction::Lload_w(i) | Instruction::Aload_w(i) => {
            stack.push(get_local(locals, usize::from(*i)));
            true
        }
        Instruction::Istore_0 | Instruction::Lstore_0 | Instruction::Astore_0 => {
            set_local(locals, 0, stack.pop().unwrap_or(Value::Unknown));
            true
        }
        Instruction::Istore_1 | Instruction::Lstore_1 | Instruction::Astore_1 => {
            set_local(locals, 1, stack.pop().unwrap_or(Value::Unknown));
            true
        }
        Instruction::Istore_2 | Instruction::Lstore_2 | Instruction::Astore_2 => {
            set_local(locals, 2, stack.pop().unwrap_or(Value::Unknown));
            true
        }
        Instruction::Istore_3 | Instruction::Lstore_3 | Instruction::Astore_3 => {
            set_local(locals, 3, stack.pop().unwrap_or(Value::Unknown));
            true
        }
        Instruction::Istore(i) | Instruction::Lstore(i) | Instruction::Astore(i) => {
            set_local(
                locals,
                usize::from(*i),
                stack.pop().unwrap_or(Value::Unknown),
            );
            true
        }
        Instruction::Istore_w(i) | Instruction::Lstore_w(i) | Instruction::Astore_w(i) => {
            set_local(
                locals,
                usize::from(*i),
                stack.pop().unwrap_or(Value::Unknown),
            );
            true
        }
        Instruction::Pop => {
            let _ = stack.pop();
            true
        }
        Instruction::Pop2 => {
            if let Some(top) = stack.pop()
                && !matches!(top, Value::Long(_))
            {
                let _ = stack.pop();
            }
            true
        }
        Instruction::Dup => {
            if let Some(top) = stack.last().cloned() {
                stack.push(top);
            }
            true
        }
        Instruction::Dup2 => {
            if let Some(top) = stack.last().cloned() {
                if matches!(top, Value::Long(_)) {
                    stack.push(top);
                } else if stack.len() >= 2
                    && let Some(prev) = stack.get(stack.len() - 2).cloned()
                {
                    stack.push(prev);
                    stack.push(top);
                }
            }
            true
        }
        Instruction::Swap => {
            let len = stack.len();
            if len >= 2 {
                stack.swap(len - 1, len - 2);
            }
            true
        }
        Instruction::I2l => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, |x| Value::Long(i64::from(x))));
            true
        }
        Instruction::L2i => {
            let v = stack.pop().and_then(|x| x.as_i64());
            stack.push(v.map_or(Value::Unknown, |x| {
                let [b0, b1, b2, b3, ..] = x.to_le_bytes();
                Value::Int(i32::from_le_bytes([b0, b1, b2, b3]))
            }));
            true
        }
        Instruction::I2b => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, |x| Value::Int(i32::from(trunc_i8(x)))));
            true
        }
        Instruction::I2s => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, |x| Value::Int(i32::from(trunc_i16(x)))));
            true
        }
        Instruction::I2c => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, |x| Value::Int(x & 0xFFFF)));
            true
        }
        Instruction::Ineg => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, |x| Value::Int(x.wrapping_neg())));
            true
        }
        Instruction::Lneg => {
            let v = stack.pop().and_then(|x| x.as_i64());
            stack.push(v.map_or(Value::Unknown, |x| Value::Long(x.wrapping_neg())));
            true
        }
        Instruction::Iadd => {
            binary_i32(stack, i32::wrapping_add);
            true
        }
        Instruction::Isub => {
            binary_i32(stack, i32::wrapping_sub);
            true
        }
        Instruction::Imul => {
            binary_i32(stack, i32::wrapping_mul);
            true
        }
        Instruction::Idiv => {
            binary_i32_checked(stack, |a, b| {
                if b == 0 {
                    None
                } else {
                    Some(a.wrapping_div(b))
                }
            });
            true
        }
        Instruction::Irem => {
            binary_i32_checked(stack, |a, b| {
                if b == 0 {
                    None
                } else {
                    Some(a.wrapping_rem(b))
                }
            });
            true
        }
        Instruction::Iand => {
            binary_i32(stack, |a, b| a & b);
            true
        }
        Instruction::Ior => {
            binary_i32(stack, |a, b| a | b);
            true
        }
        Instruction::Ixor => {
            binary_i32(stack, |a, b| a ^ b);
            true
        }
        Instruction::Ishl => {
            binary_i32(stack, |a, b| a.wrapping_shl(b.cast_unsigned() & 0x1F));
            true
        }
        Instruction::Ishr => {
            binary_i32(stack, |a, b| a.wrapping_shr(b.cast_unsigned() & 0x1F));
            true
        }
        Instruction::Iushr => {
            binary_i32(stack, |a, b| {
                a.cast_unsigned()
                    .wrapping_shr(b.cast_unsigned() & 0x1F)
                    .cast_signed()
            });
            true
        }
        Instruction::Ladd => {
            binary_i64(stack, i64::wrapping_add);
            true
        }
        Instruction::Lsub => {
            binary_i64(stack, i64::wrapping_sub);
            true
        }
        Instruction::Lmul => {
            binary_i64(stack, i64::wrapping_mul);
            true
        }
        Instruction::Ldiv => {
            binary_i64_checked(stack, |a, b| {
                if b == 0 {
                    None
                } else {
                    Some(a.wrapping_div(b))
                }
            });
            true
        }
        Instruction::Lrem => {
            binary_i64_checked(stack, |a, b| {
                if b == 0 {
                    None
                } else {
                    Some(a.wrapping_rem(b))
                }
            });
            true
        }
        Instruction::Land => {
            binary_i64(stack, |a, b| a & b);
            true
        }
        Instruction::Lor => {
            binary_i64(stack, |a, b| a | b);
            true
        }
        Instruction::Lxor => {
            binary_i64(stack, |a, b| a ^ b);
            true
        }
        Instruction::Lshl => {
            let rhs = stack.pop().and_then(|x| x.as_i32());
            let lhs = stack.pop().and_then(|x| x.as_i64());
            stack.push(match (lhs, rhs) {
                (Some(a), Some(b)) => Value::Long(a.wrapping_shl(b.cast_unsigned() & 0x3F)),
                _ => Value::Unknown,
            });
            true
        }
        Instruction::Lshr => {
            let rhs = stack.pop().and_then(|x| x.as_i32());
            let lhs = stack.pop().and_then(|x| x.as_i64());
            stack.push(match (lhs, rhs) {
                (Some(a), Some(b)) => Value::Long(a.wrapping_shr(b.cast_unsigned() & 0x3F)),
                _ => Value::Unknown,
            });
            true
        }
        Instruction::Lushr => {
            let rhs = stack.pop().and_then(|x| x.as_i32());
            let lhs = stack.pop().and_then(|x| x.as_i64());
            stack.push(match (lhs, rhs) {
                (Some(a), Some(b)) => Value::Long(
                    a.cast_unsigned()
                        .wrapping_shr(b.cast_unsigned() & 0x3F)
                        .cast_signed(),
                ),
                _ => Value::Unknown,
            });
            true
        }
        Instruction::Invokestatic(index) => eval_invokestatic(class_file, *index, stack, depth),
        Instruction::Invokevirtual(index) => eval_invokevirtual(class_file, *index, stack),
        _ => false,
    }
}

fn load_constant(class_file: &ClassFile<'_>, index: u16) -> Value {
    match class_file.constant_pool.try_get(index) {
        Ok(Constant::Integer(v)) => Value::Int(*v),
        Ok(Constant::Long(v)) => Value::Long(*v),
        Ok(Constant::String(utf8_idx)) => class_file
            .constant_pool
            .try_get_utf8(*utf8_idx)
            .ok()
            .map_or(Value::Unknown, |s| {
                Value::String(s.to_str_lossy().into_owned())
            }),
        _ => Value::Unknown,
    }
}

fn get_local(locals: &[Value], index: usize) -> Value {
    locals.get(index).cloned().unwrap_or(Value::Unknown)
}

fn set_local(locals: &mut Vec<Value>, index: usize, value: Value) {
    if locals.len() <= index {
        locals.resize(index + 1, Value::Unknown);
    }
    if let Some(slot) = locals.get_mut(index) {
        *slot = value;
    }
}

fn binary_i32(stack: &mut Vec<Value>, op: fn(i32, i32) -> i32) {
    let rhs = stack.pop().and_then(|x| x.as_i32());
    let lhs = stack.pop().and_then(|x| x.as_i32());
    stack.push(match (lhs, rhs) {
        (Some(a), Some(b)) => Value::Int(op(a, b)),
        _ => Value::Unknown,
    });
}

fn binary_i32_checked(stack: &mut Vec<Value>, op: fn(i32, i32) -> Option<i32>) {
    let rhs = stack.pop().and_then(|x| x.as_i32());
    let lhs = stack.pop().and_then(|x| x.as_i32());
    stack.push(match (lhs, rhs).and_then_pair(op) {
        Some(v) => Value::Int(v),
        None => Value::Unknown,
    });
}

fn binary_i64(stack: &mut Vec<Value>, op: fn(i64, i64) -> i64) {
    let rhs = stack.pop().and_then(|x| x.as_i64());
    let lhs = stack.pop().and_then(|x| x.as_i64());
    stack.push(match (lhs, rhs) {
        (Some(a), Some(b)) => Value::Long(op(a, b)),
        _ => Value::Unknown,
    });
}

fn binary_i64_checked(stack: &mut Vec<Value>, op: fn(i64, i64) -> Option<i64>) {
    let rhs = stack.pop().and_then(|x| x.as_i64());
    let lhs = stack.pop().and_then(|x| x.as_i64());
    stack.push(match (lhs, rhs).and_then_pair(op) {
        Some(v) => Value::Long(v),
        None => Value::Unknown,
    });
}

trait OptionPairExt<T> {
    fn and_then_pair(self, op: fn(T, T) -> Option<T>) -> Option<T>;
}

impl<T> OptionPairExt<T> for (Option<T>, Option<T>) {
    fn and_then_pair(self, op: fn(T, T) -> Option<T>) -> Option<T> {
        match self {
            (Some(a), Some(b)) => op(a, b),
            _ => None,
        }
    }
}

fn eval_invokestatic(
    class_file: &ClassFile<'_>,
    index: u16,
    stack: &mut Vec<Value>,
    depth: usize,
) -> bool {
    let Ok((class_index, nat_index)) = class_file.constant_pool.try_get_method_ref(index) else {
        return false;
    };
    let Ok(owner) = class_file.constant_pool.try_get_class(*class_index) else {
        return false;
    };
    let Ok((name_index, desc_index)) = class_file.constant_pool.try_get_name_and_type(*nat_index)
    else {
        return false;
    };
    let Ok(name) = class_file.constant_pool.try_get_utf8(*name_index) else {
        return false;
    };
    let Ok(desc) = class_file.constant_pool.try_get_utf8(*desc_index) else {
        return false;
    };

    match (owner.as_bytes(), name.as_bytes(), desc.as_bytes()) {
        (b"java/lang/Long", b"valueOf", b"(J)Ljava/lang/Long;") => {
            let v = stack.pop().and_then(|x| x.as_i64());
            stack.push(v.map_or(Value::Unknown, Value::Long));
            true
        }
        (
            b"java/lang/Long",
            b"parseLong" | b"valueOf",
            b"(Ljava/lang/String;)J" | b"(Ljava/lang/String;)Ljava/lang/Long;",
        ) => {
            let v = stack.pop().and_then(|x| {
                let s = x.as_str()?;
                s.parse::<i64>().ok()
            });
            stack.push(v.map_or(Value::Unknown, Value::Long));
            true
        }
        (
            b"java/lang/Integer" | b"java/lang/Short" | b"java/lang/Byte" | b"java/lang/Character",
            b"valueOf",
            b"(I)Ljava/lang/Integer;"
            | b"(S)Ljava/lang/Short;"
            | b"(B)Ljava/lang/Byte;"
            | b"(C)Ljava/lang/Character;",
        ) => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, Value::Int));
            true
        }
        _ => {
            if let Ok(this_name) = class_file.class_name()
                && owner.as_bytes() == this_name.as_bytes()
                && desc.as_bytes().starts_with(b"()")
                && let Some(val) =
                    eval_helper_method(class_file, name.as_bytes(), desc.as_bytes(), depth)
            {
                stack.push(val);
                return true;
            }
            false
        }
    }
}

fn eval_invokevirtual(class_file: &ClassFile<'_>, index: u16, stack: &mut Vec<Value>) -> bool {
    let Ok((class_index, nat_index)) = class_file.constant_pool.try_get_method_ref(index) else {
        return false;
    };
    let Ok(owner) = class_file.constant_pool.try_get_class(*class_index) else {
        return false;
    };
    let Ok((name_index, desc_index)) = class_file.constant_pool.try_get_name_and_type(*nat_index)
    else {
        return false;
    };
    let Ok(name) = class_file.constant_pool.try_get_utf8(*name_index) else {
        return false;
    };
    let Ok(desc) = class_file.constant_pool.try_get_utf8(*desc_index) else {
        return false;
    };

    match (owner.as_bytes(), name.as_bytes(), desc.as_bytes()) {
        (b"java/lang/Long", b"longValue", b"()J") => {
            let v = stack.pop().and_then(|x| x.as_i64());
            stack.push(v.map_or(Value::Unknown, Value::Long));
            true
        }
        (
            b"java/lang/Integer" | b"java/lang/Short" | b"java/lang/Byte" | b"java/lang/Character",
            b"intValue" | b"shortValue" | b"byteValue" | b"charValue",
            b"()I" | b"()S" | b"()B" | b"()C",
        ) => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, Value::Int));
            true
        }
        (b"java/lang/Integer" | b"java/lang/Short" | b"java/lang/Byte", b"longValue", b"()J") => {
            let v = stack.pop().and_then(|x| x.as_i32());
            stack.push(v.map_or(Value::Unknown, |x| Value::Long(i64::from(x))));
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widen_value_rejects_non_integral_descriptor() {
        assert_eq!(widen_value_for_descriptor(&Value::Long(42), b"D"), None);
    }
}
