//! `Code` attribute, JVM bytecode instruction, exception table, line number table, local variable
//! table, and `StackMapTable` formatting matching `OpenJDK` `javap`.

use crate::attribute_writer;
use crate::constant_writer::{
    format_instruction_comment, resolve_class_internal, resolve_utf8_or_fallback, string_value,
};
use crate::options::Options;
use crate::signature::compute_args_size;
use crate::writer::{IndentWriter, LINE_SEPARATOR};
use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, LineNumber, LocalVariableTable,
    LocalVariableTypeTable, LookupSwitch, StackFrame, TableSwitch, VerificationType,
};
use ristretto_classfile::{ConstantPool, MethodAccessFlags};
use std::fmt::{self, Write};

/// Write a `Code` attribute according to `options` (`-c`, `-l`, `-v`).
#[expect(
    clippy::too_many_arguments,
    reason = "Code attribute rendering requires class, method, and option context"
)]
pub(crate) fn write_code<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    this_class: u16,
    method_flags: MethodAccessFlags,
    method_descriptor: &str,
    max_stack: u16,
    max_locals: u16,
    code: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    attributes: &[Attribute],
    options: &Options,
) -> fmt::Result {
    writer.println("Code:")?;
    writer.indent(1);

    if options.verbose {
        let is_static = method_flags.contains(MethodAccessFlags::STATIC);
        let args_size = compute_args_size(method_descriptor, is_static);
        writer.println_fmt(format_args!(
            "stack={max_stack}, locals={max_locals}, args_size={args_size}"
        ))?;
    }

    for (offset, instruction) in Instruction::with_offsets(code) {
        write_instruction(writer, cp, this_class, offset, instruction)?;
    }

    if !exception_table.is_empty() {
        write_exception_table(writer, cp, exception_table)?;
    }

    if options.verbose {
        for attribute in attributes {
            write_code_attribute(writer, cp, attribute)?;
        }
    } else if options.effective_line_and_local_tables() {
        for attribute in attributes {
            match attribute {
                Attribute::LineNumberTable { line_numbers, .. } => {
                    write_line_number_table(writer, line_numbers)?;
                }
                Attribute::LocalVariableTable { variables, .. } => {
                    write_local_variable_table(writer, cp, variables)?;
                }
                _ => {}
            }
        }
    }

    writer.indent(-1);
    Ok(())
}

fn write_code_attribute<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    attribute: &Attribute,
) -> fmt::Result {
    match attribute {
        Attribute::LineNumberTable { line_numbers, .. } => {
            write_line_number_table(writer, line_numbers)
        }
        Attribute::LocalVariableTable { variables, .. } => {
            write_local_variable_table(writer, cp, variables)
        }
        Attribute::LocalVariableTypeTable { variable_types, .. } => {
            write_local_variable_type_table(writer, cp, variable_types)
        }
        Attribute::StackMapTable { frames, .. } => write_stack_map_table(writer, cp, frames),
        other => attribute_writer::write_attribute(writer, cp, other),
    }
}

fn write_exception_table<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    entries: &[ExceptionTableEntry],
) -> fmt::Result {
    writer.println("Exception table:")?;
    writer.indent(1);
    writer.println(" from    to  target type")?;
    for entry in entries {
        let from = entry.range_pc.start;
        let to = entry.range_pc.end;
        let target = entry.handler_pc;
        if entry.catch_type == 0 {
            writer.println_fmt(format_args!("{from:>6}{to:>6}{target:>6}   any"))?;
        } else {
            let class_name = resolve_class_internal(cp, entry.catch_type)
                .unwrap_or_else(|| format!("#{}", entry.catch_type));
            writer.println_fmt(format_args!(
                "{from:>6}{to:>6}{target:>6}   Class {class_name}"
            ))?;
        }
    }
    writer.indent(-1);
    Ok(())
}

fn write_line_number_table<W: Write>(
    writer: &mut IndentWriter<W>,
    line_numbers: &[LineNumber],
) -> fmt::Result {
    writer.println("LineNumberTable:")?;
    writer.indent(1);
    for entry in line_numbers {
        writer.println_fmt(format_args!(
            "line {}: {}",
            entry.line_number, entry.start_pc
        ))?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_local_variable_table<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    variables: &[LocalVariableTable],
) -> fmt::Result {
    writer.println("LocalVariableTable:")?;
    writer.indent(1);
    writer.println("Start  Length  Slot  Name   Signature")?;
    for var in variables {
        let name = resolve_utf8_or_fallback(cp, var.name_index);
        let descriptor = resolve_utf8_or_fallback(cp, var.descriptor_index);
        writer.println_fmt(format_args!(
            "{:>5} {:>7} {:>5} {:>5}   {descriptor}",
            var.start_pc, var.length, var.index, name
        ))?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_local_variable_type_table<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    variable_types: &[LocalVariableTypeTable],
) -> fmt::Result {
    writer.println("LocalVariableTypeTable:")?;
    writer.indent(1);
    writer.println("Start  Length  Slot  Name   Signature")?;
    for var in variable_types {
        let name = resolve_utf8_or_fallback(cp, var.name_index);
        let signature = resolve_utf8_or_fallback(cp, var.signature_index);
        writer.println_fmt(format_args!(
            "{:>5} {:>7} {:>5} {:>5}   {signature}",
            var.start_pc, var.length, var.index, name
        ))?;
    }
    writer.indent(-1);
    Ok(())
}

fn write_stack_map_table<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    frames: &[StackFrame],
) -> fmt::Result {
    writer.println_fmt(format_args!(
        "StackMapTable: number_of_entries = {}",
        frames.len()
    ))?;
    writer.indent(1);
    for frame in frames {
        match frame {
            StackFrame::SameFrame { frame_type } => {
                writer.println_fmt(format_args!("frame_type = {frame_type} /* same */"))?;
            }
            StackFrame::SameLocals1StackItemFrame { frame_type, stack } => {
                writer.println_fmt(format_args!(
                    "frame_type = {frame_type} /* same_locals_1_stack_item */"
                ))?;
                writer.indent(1);
                write_verification_list(writer, cp, "stack", stack)?;
                writer.indent(-1);
            }
            StackFrame::SameLocals1StackItemFrameExtended {
                frame_type,
                offset_delta,
                stack,
            } => {
                writer.println_fmt(format_args!(
                    "frame_type = {frame_type} /* same_locals_1_stack_item_frame_extended */"
                ))?;
                writer.indent(1);
                writer.println_fmt(format_args!("offset_delta = {offset_delta}"))?;
                write_verification_list(writer, cp, "stack", stack)?;
                writer.indent(-1);
            }
            StackFrame::ChopFrame {
                frame_type,
                offset_delta,
            } => {
                writer.println_fmt(format_args!("frame_type = {frame_type} /* chop */"))?;
                writer.indent(1);
                writer.println_fmt(format_args!("offset_delta = {offset_delta}"))?;
                writer.indent(-1);
            }
            StackFrame::SameFrameExtended {
                frame_type,
                offset_delta,
            } => {
                writer.println_fmt(format_args!(
                    "frame_type = {frame_type} /* same_frame_extended */"
                ))?;
                writer.indent(1);
                writer.println_fmt(format_args!("offset_delta = {offset_delta}"))?;
                writer.indent(-1);
            }
            StackFrame::AppendFrame {
                frame_type,
                offset_delta,
                locals,
            } => {
                writer.println_fmt(format_args!("frame_type = {frame_type} /* append */"))?;
                writer.indent(1);
                writer.println_fmt(format_args!("offset_delta = {offset_delta}"))?;
                write_verification_list(writer, cp, "locals", locals)?;
                writer.indent(-1);
            }
            StackFrame::FullFrame {
                frame_type,
                offset_delta,
                locals,
                stack,
            } => {
                writer.println_fmt(format_args!("frame_type = {frame_type} /* full_frame */"))?;
                writer.indent(1);
                writer.println_fmt(format_args!("offset_delta = {offset_delta}"))?;
                write_verification_list(writer, cp, "locals", locals)?;
                write_verification_list(writer, cp, "stack", stack)?;
                writer.indent(-1);
            }
        }
    }
    writer.indent(-1);
    Ok(())
}

fn write_verification_list<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    label: &str,
    items: &[VerificationType],
) -> fmt::Result {
    if items.is_empty() {
        writer.println_fmt(format_args!("{label} = []"))
    } else {
        writer.print_fmt(format_args!("{label} = [ "))?;
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                writer.print(", ")?;
            }
            write_verification_type(writer, cp, item)?;
        }
        writer.println(" ]")
    }
}

fn write_verification_type<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    vtype: &VerificationType,
) -> fmt::Result {
    match vtype {
        VerificationType::Top => writer.print("top"),
        VerificationType::Integer => writer.print("int"),
        VerificationType::Float => writer.print("float"),
        VerificationType::Double => writer.print("double"),
        VerificationType::Long => writer.print("long"),
        VerificationType::Null => writer.print("null"),
        VerificationType::UninitializedThis => writer.print("this"),
        VerificationType::Object { cpool_index } => {
            let class_name = string_value(cp, *cpool_index);
            writer.print_fmt(format_args!("class {class_name}"))
        }
        VerificationType::Uninitialized { offset } => {
            writer.print_fmt(format_args!("uninitialized {offset}"))
        }
    }
}

/// Format an opcode name padded to 14 characters (minimum 1 trailing space).
fn write_opcode_padded<W: Write>(writer: &mut IndentWriter<W>, mnemonic: &str) -> fmt::Result {
    writer.print(mnemonic)?;
    let padding = 14usize.saturating_sub(mnemonic.len()).max(1);
    for _ in 0..padding {
        writer.print(" ")?;
    }
    Ok(())
}

fn write_cp_ref_instruction<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    this_class: u16,
    mnemonic: &str,
    cp_index: u16,
) -> fmt::Result {
    write_opcode_padded(writer, mnemonic)?;
    writer.print_fmt(format_args!("#{cp_index}"))?;
    writer.tab();
    writer.println_fmt(format_args!(
        "// {}",
        format_instruction_comment(cp, this_class, cp_index)
    ))
}

fn write_cp_ref_pair_instruction<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    this_class: u16,
    mnemonic: &str,
    cp_index: u16,
    second: u8,
) -> fmt::Result {
    write_opcode_padded(writer, mnemonic)?;
    writer.print_fmt(format_args!("#{cp_index},  {second}"))?;
    writer.tab();
    writer.println_fmt(format_args!(
        "// {}",
        format_instruction_comment(cp, this_class, cp_index)
    ))
}

fn write_branch_instruction<W: Write>(
    writer: &mut IndentWriter<W>,
    mnemonic: &str,
    offset: usize,
    delta: i32,
) -> fmt::Result {
    let target = i64::try_from(offset).unwrap_or(0) + i64::from(delta);
    write_opcode_padded(writer, mnemonic)?;
    writer.println_fmt(format_args!("{target}"))
}

fn write_local_instruction<W: Write>(
    writer: &mut IndentWriter<W>,
    mnemonic: &str,
    index: u16,
) -> fmt::Result {
    write_opcode_padded(writer, mnemonic)?;
    writer.println_fmt(format_args!("{index}"))
}

// OpenJDK uses Formatter's native %n before each key and a literal LF before default.
fn write_tableswitch<W: Write>(
    writer: &mut IndentWriter<W>,
    offset: usize,
    switch: &TableSwitch,
) -> fmt::Result {
    let base = i64::try_from(offset).unwrap_or(0);
    write_opcode_padded(writer, "tableswitch")?;
    writer.print_fmt(format_args!("{{ // {} to {}", switch.low, switch.high))?;
    for (idx, rel) in switch.offsets.iter().enumerate() {
        let key = i64::from(switch.low) + i64::try_from(idx).unwrap_or(0);
        let target = base + i64::from(*rel);
        writer.print_fmt(format_args!("{LINE_SEPARATOR}{key:>18}: {target}"))?;
    }
    writer.newline()?;
    let default_target = base + i64::from(switch.default);
    writer.println_fmt(format_args!("{:>18}: {default_target}", "default"))?;
    writer.println("      }")
}

fn write_lookupswitch<W: Write>(
    writer: &mut IndentWriter<W>,
    offset: usize,
    switch: &LookupSwitch,
) -> fmt::Result {
    let base = i64::try_from(offset).unwrap_or(0);
    write_opcode_padded(writer, "lookupswitch")?;
    writer.print_fmt(format_args!("{{ // {}", switch.pairs.len()))?;
    for (key, rel) in &switch.pairs {
        let target = base + i64::from(*rel);
        writer.print_fmt(format_args!("{LINE_SEPARATOR}{key:>18}: {target}"))?;
    }
    writer.newline()?;
    let default_target = base + i64::from(switch.default);
    writer.println_fmt(format_args!("{:>18}: {default_target}", "default"))?;
    writer.println("      }")
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive match across all 200+ JVMS bytecode instructions"
)]
fn write_instruction<W: Write>(
    writer: &mut IndentWriter<W>,
    cp: &ConstantPool<'_>,
    this_class: u16,
    offset: usize,
    instruction: &Instruction,
) -> fmt::Result {
    writer.print_fmt(format_args!("{offset:>4}: "))?;
    match instruction {
        // Immediate pushes
        Instruction::Bipush(v) => {
            write_opcode_padded(writer, "bipush")?;
            writer.println_fmt(format_args!("{v}"))
        }
        Instruction::Sipush(v) => {
            write_opcode_padded(writer, "sipush")?;
            writer.println_fmt(format_args!("{v}"))
        }
        // Constant pool loads
        Instruction::Ldc(idx) => {
            write_cp_ref_instruction(writer, cp, this_class, "ldc", u16::from(*idx))
        }
        Instruction::Ldc_w(idx) => write_cp_ref_instruction(writer, cp, this_class, "ldc_w", *idx),
        Instruction::Ldc2_w(idx) => {
            write_cp_ref_instruction(writer, cp, this_class, "ldc2_w", *idx)
        }
        // Local variable loads/stores (normal & wide)
        Instruction::Iload(i) => write_local_instruction(writer, "iload", u16::from(*i)),
        Instruction::Lload(i) => write_local_instruction(writer, "lload", u16::from(*i)),
        Instruction::Fload(i) => write_local_instruction(writer, "fload", u16::from(*i)),
        Instruction::Dload(i) => write_local_instruction(writer, "dload", u16::from(*i)),
        Instruction::Aload(i) => write_local_instruction(writer, "aload", u16::from(*i)),
        Instruction::Istore(i) => write_local_instruction(writer, "istore", u16::from(*i)),
        Instruction::Lstore(i) => write_local_instruction(writer, "lstore", u16::from(*i)),
        Instruction::Fstore(i) => write_local_instruction(writer, "fstore", u16::from(*i)),
        Instruction::Dstore(i) => write_local_instruction(writer, "dstore", u16::from(*i)),
        Instruction::Astore(i) => write_local_instruction(writer, "astore", u16::from(*i)),
        Instruction::Ret(i) => write_local_instruction(writer, "ret", u16::from(*i)),
        Instruction::Iload_w(i) => write_local_instruction(writer, "iload_w", *i),
        Instruction::Lload_w(i) => write_local_instruction(writer, "lload_w", *i),
        Instruction::Fload_w(i) => write_local_instruction(writer, "fload_w", *i),
        Instruction::Dload_w(i) => write_local_instruction(writer, "dload_w", *i),
        Instruction::Aload_w(i) => write_local_instruction(writer, "aload_w", *i),
        Instruction::Istore_w(i) => write_local_instruction(writer, "istore_w", *i),
        Instruction::Lstore_w(i) => write_local_instruction(writer, "lstore_w", *i),
        Instruction::Fstore_w(i) => write_local_instruction(writer, "fstore_w", *i),
        Instruction::Dstore_w(i) => write_local_instruction(writer, "dstore_w", *i),
        Instruction::Astore_w(i) => write_local_instruction(writer, "astore_w", *i),
        Instruction::Ret_w(i) => write_local_instruction(writer, "ret_w", *i),
        // Increments
        Instruction::Iinc(idx, delta) => {
            write_opcode_padded(writer, "iinc")?;
            writer.println_fmt(format_args!("{idx}, {delta}"))
        }
        Instruction::Iinc_w(idx, delta) => {
            write_opcode_padded(writer, "iinc_w")?;
            writer.println_fmt(format_args!("{idx}, {delta}"))
        }
        // Branches
        Instruction::Ifeq(d) => write_branch_instruction(writer, "ifeq", offset, i32::from(*d)),
        Instruction::Ifne(d) => write_branch_instruction(writer, "ifne", offset, i32::from(*d)),
        Instruction::Iflt(d) => write_branch_instruction(writer, "iflt", offset, i32::from(*d)),
        Instruction::Ifge(d) => write_branch_instruction(writer, "ifge", offset, i32::from(*d)),
        Instruction::Ifgt(d) => write_branch_instruction(writer, "ifgt", offset, i32::from(*d)),
        Instruction::Ifle(d) => write_branch_instruction(writer, "ifle", offset, i32::from(*d)),
        Instruction::If_icmpeq(d) => {
            write_branch_instruction(writer, "if_icmpeq", offset, i32::from(*d))
        }
        Instruction::If_icmpne(d) => {
            write_branch_instruction(writer, "if_icmpne", offset, i32::from(*d))
        }
        Instruction::If_icmplt(d) => {
            write_branch_instruction(writer, "if_icmplt", offset, i32::from(*d))
        }
        Instruction::If_icmpge(d) => {
            write_branch_instruction(writer, "if_icmpge", offset, i32::from(*d))
        }
        Instruction::If_icmpgt(d) => {
            write_branch_instruction(writer, "if_icmpgt", offset, i32::from(*d))
        }
        Instruction::If_icmple(d) => {
            write_branch_instruction(writer, "if_icmple", offset, i32::from(*d))
        }
        Instruction::If_acmpeq(d) => {
            write_branch_instruction(writer, "if_acmpeq", offset, i32::from(*d))
        }
        Instruction::If_acmpne(d) => {
            write_branch_instruction(writer, "if_acmpne", offset, i32::from(*d))
        }
        Instruction::Goto(d) => write_branch_instruction(writer, "goto", offset, i32::from(*d)),
        Instruction::Jsr(d) => write_branch_instruction(writer, "jsr", offset, i32::from(*d)),
        Instruction::Ifnull(d) => write_branch_instruction(writer, "ifnull", offset, i32::from(*d)),
        Instruction::Ifnonnull(d) => {
            write_branch_instruction(writer, "ifnonnull", offset, i32::from(*d))
        }
        Instruction::Goto_w(d) => write_branch_instruction(writer, "goto_w", offset, *d),
        Instruction::Jsr_w(d) => write_branch_instruction(writer, "jsr_w", offset, *d),
        // Switches
        Instruction::Tableswitch(switch) => write_tableswitch(writer, offset, switch),
        Instruction::Lookupswitch(switch) => write_lookupswitch(writer, offset, switch),
        // Field & Method CP references
        Instruction::Getstatic(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "getstatic", *i)
        }
        Instruction::Putstatic(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "putstatic", *i)
        }
        Instruction::Getfield(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "getfield", *i)
        }
        Instruction::Putfield(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "putfield", *i)
        }
        Instruction::Invokevirtual(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "invokevirtual", *i)
        }
        Instruction::Invokespecial(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "invokespecial", *i)
        }
        Instruction::Invokestatic(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "invokestatic", *i)
        }
        Instruction::Invokeinterface(i, count) => {
            write_cp_ref_pair_instruction(writer, cp, this_class, "invokeinterface", *i, *count)
        }
        Instruction::Invokedynamic(i) => {
            write_cp_ref_pair_instruction(writer, cp, this_class, "invokedynamic", *i, 0)
        }
        Instruction::New(i) => write_cp_ref_instruction(writer, cp, this_class, "new", *i),
        Instruction::Newarray(atype) => {
            // OpenJDK CodeWriter prints `newarray       <type>` (15-column opcode prefix).
            let name = array_type_name(atype);
            writer.println_fmt(format_args!("newarray       {name}"))
        }
        Instruction::Anewarray(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "anewarray", *i)
        }
        Instruction::Checkcast(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "checkcast", *i)
        }
        Instruction::Instanceof(i) => {
            write_cp_ref_instruction(writer, cp, this_class, "instanceof", *i)
        }
        Instruction::Multianewarray(i, dims) => {
            write_cp_ref_pair_instruction(writer, cp, this_class, "multianewarray", *i, *dims)
        }
        // Zero-operand instructions
        other => writer.println(zero_operand_mnemonic(other)),
    }
}

fn array_type_name(atype: &ArrayType) -> &'static str {
    match atype {
        ArrayType::Boolean => "boolean",
        ArrayType::Char => "char",
        ArrayType::Float => "float",
        ArrayType::Double => "double",
        ArrayType::Byte => "byte",
        ArrayType::Short => "short",
        ArrayType::Int => "int",
        ArrayType::Long => "long",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "maps every zero-operand JVMS instruction to its canonical mnemonic"
)]
fn zero_operand_mnemonic(instruction: &Instruction) -> &'static str {
    match instruction {
        Instruction::Nop => "nop",
        Instruction::Aconst_null => "aconst_null",
        Instruction::Iconst_m1 => "iconst_m1",
        Instruction::Iconst_0 => "iconst_0",
        Instruction::Iconst_1 => "iconst_1",
        Instruction::Iconst_2 => "iconst_2",
        Instruction::Iconst_3 => "iconst_3",
        Instruction::Iconst_4 => "iconst_4",
        Instruction::Iconst_5 => "iconst_5",
        Instruction::Lconst_0 => "lconst_0",
        Instruction::Lconst_1 => "lconst_1",
        Instruction::Fconst_0 => "fconst_0",
        Instruction::Fconst_1 => "fconst_1",
        Instruction::Fconst_2 => "fconst_2",
        Instruction::Dconst_0 => "dconst_0",
        Instruction::Dconst_1 => "dconst_1",
        Instruction::Iload_0 => "iload_0",
        Instruction::Iload_1 => "iload_1",
        Instruction::Iload_2 => "iload_2",
        Instruction::Iload_3 => "iload_3",
        Instruction::Lload_0 => "lload_0",
        Instruction::Lload_1 => "lload_1",
        Instruction::Lload_2 => "lload_2",
        Instruction::Lload_3 => "lload_3",
        Instruction::Fload_0 => "fload_0",
        Instruction::Fload_1 => "fload_1",
        Instruction::Fload_2 => "fload_2",
        Instruction::Fload_3 => "fload_3",
        Instruction::Dload_0 => "dload_0",
        Instruction::Dload_1 => "dload_1",
        Instruction::Dload_2 => "dload_2",
        Instruction::Dload_3 => "dload_3",
        Instruction::Aload_0 => "aload_0",
        Instruction::Aload_1 => "aload_1",
        Instruction::Aload_2 => "aload_2",
        Instruction::Aload_3 => "aload_3",
        Instruction::Iaload => "iaload",
        Instruction::Laload => "laload",
        Instruction::Faload => "faload",
        Instruction::Daload => "daload",
        Instruction::Aaload => "aaload",
        Instruction::Baload => "baload",
        Instruction::Caload => "caload",
        Instruction::Saload => "saload",
        Instruction::Istore_0 => "istore_0",
        Instruction::Istore_1 => "istore_1",
        Instruction::Istore_2 => "istore_2",
        Instruction::Istore_3 => "istore_3",
        Instruction::Lstore_0 => "lstore_0",
        Instruction::Lstore_1 => "lstore_1",
        Instruction::Lstore_2 => "lstore_2",
        Instruction::Lstore_3 => "lstore_3",
        Instruction::Fstore_0 => "fstore_0",
        Instruction::Fstore_1 => "fstore_1",
        Instruction::Fstore_2 => "fstore_2",
        Instruction::Fstore_3 => "fstore_3",
        Instruction::Dstore_0 => "dstore_0",
        Instruction::Dstore_1 => "dstore_1",
        Instruction::Dstore_2 => "dstore_2",
        Instruction::Dstore_3 => "dstore_3",
        Instruction::Astore_0 => "astore_0",
        Instruction::Astore_1 => "astore_1",
        Instruction::Astore_2 => "astore_2",
        Instruction::Astore_3 => "astore_3",
        Instruction::Iastore => "iastore",
        Instruction::Lastore => "lastore",
        Instruction::Fastore => "fastore",
        Instruction::Dastore => "dastore",
        Instruction::Aastore => "aastore",
        Instruction::Bastore => "bastore",
        Instruction::Castore => "castore",
        Instruction::Sastore => "sastore",
        Instruction::Pop => "pop",
        Instruction::Pop2 => "pop2",
        Instruction::Dup => "dup",
        Instruction::Dup_x1 => "dup_x1",
        Instruction::Dup_x2 => "dup_x2",
        Instruction::Dup2 => "dup2",
        Instruction::Dup2_x1 => "dup2_x1",
        Instruction::Dup2_x2 => "dup2_x2",
        Instruction::Swap => "swap",
        Instruction::Iadd => "iadd",
        Instruction::Ladd => "ladd",
        Instruction::Fadd => "fadd",
        Instruction::Dadd => "dadd",
        Instruction::Isub => "isub",
        Instruction::Lsub => "lsub",
        Instruction::Fsub => "fsub",
        Instruction::Dsub => "dsub",
        Instruction::Imul => "imul",
        Instruction::Lmul => "lmul",
        Instruction::Fmul => "fmul",
        Instruction::Dmul => "dmul",
        Instruction::Idiv => "idiv",
        Instruction::Ldiv => "ldiv",
        Instruction::Fdiv => "fdiv",
        Instruction::Ddiv => "ddiv",
        Instruction::Irem => "irem",
        Instruction::Lrem => "lrem",
        Instruction::Frem => "frem",
        Instruction::Drem => "drem",
        Instruction::Ineg => "ineg",
        Instruction::Lneg => "lneg",
        Instruction::Fneg => "fneg",
        Instruction::Dneg => "dneg",
        Instruction::Ishl => "ishl",
        Instruction::Lshl => "lshl",
        Instruction::Ishr => "ishr",
        Instruction::Lshr => "lshr",
        Instruction::Iushr => "iushr",
        Instruction::Lushr => "lushr",
        Instruction::Iand => "iand",
        Instruction::Land => "land",
        Instruction::Ior => "ior",
        Instruction::Lor => "lor",
        Instruction::Ixor => "ixor",
        Instruction::Lxor => "lxor",
        Instruction::I2l => "i2l",
        Instruction::I2f => "i2f",
        Instruction::I2d => "i2d",
        Instruction::L2i => "l2i",
        Instruction::L2f => "l2f",
        Instruction::L2d => "l2d",
        Instruction::F2i => "f2i",
        Instruction::F2l => "f2l",
        Instruction::F2d => "f2d",
        Instruction::D2i => "d2i",
        Instruction::D2l => "d2l",
        Instruction::D2f => "d2f",
        Instruction::I2b => "i2b",
        Instruction::I2c => "i2c",
        Instruction::I2s => "i2s",
        Instruction::Lcmp => "lcmp",
        Instruction::Fcmpl => "fcmpl",
        Instruction::Fcmpg => "fcmpg",
        Instruction::Dcmpl => "dcmpl",
        Instruction::Dcmpg => "dcmpg",
        Instruction::Ireturn => "ireturn",
        Instruction::Lreturn => "lreturn",
        Instruction::Freturn => "freturn",
        Instruction::Dreturn => "dreturn",
        Instruction::Areturn => "areturn",
        Instruction::Return => "return",
        Instruction::Arraylength => "arraylength",
        Instruction::Athrow => "athrow",
        Instruction::Monitorenter => "monitorenter",
        Instruction::Monitorexit => "monitorexit",
        Instruction::Wide => "wide",
        Instruction::Breakpoint => "breakpoint",
        Instruction::Impdep1 => "impdep1",
        Instruction::Impdep2 => "impdep2",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_non_verbose_extra_attr_invalid_catch_type_and_mnemonic_fallback() {
        let cp = ConstantPool::default();
        let mut out = String::new();
        let mut writer = IndentWriter::new(&mut out);
        let options = Options {
            show_disassembled: true,
            show_line_and_local_variable_tables: true,
            verbose: false,
            ..Options::default()
        };
        let attrs = vec![Attribute::StackMapTable {
            name_index: 1,
            frames: Vec::new(),
        }];
        let exc = vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 1,
            catch_type: 99,
        }];
        write_code(
            &mut writer,
            &cp,
            1,
            MethodAccessFlags::empty(),
            "()V",
            1,
            1,
            &[Instruction::Return],
            &exc,
            &attrs,
            &options,
        )
        .unwrap();
        assert!(out.contains("Class #99"));
        assert_eq!(zero_operand_mnemonic(&Instruction::Ldc(1)), "unknown");
    }
}
