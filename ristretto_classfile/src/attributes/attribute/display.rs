use super::Attribute;
use crate::attributes::Instruction;
use crate::display::indent_lines;
use std::fmt;

impl fmt::Display for Attribute {
    /// Implements the `Display` trait for `Attribute` to provide human-readable output.
    ///
    /// This implementation provides specialized formatting for certain attribute types:
    /// - `Code` attributes show detailed bytecode instructions with line numbers and offsets
    /// - `StackMapTable` attributes display frames in a structured format
    /// - Other attributes fall back to a Debug-like representation
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::attributes::{Attribute, LineNumber};
    /// use ristretto_classfile::attributes::Instruction;
    ///
    /// // Create a LineNumberTable attribute
    /// let line_number_table = Attribute::LineNumberTable {
    ///     name_index: 1,
    ///     line_numbers: vec![
    ///         LineNumber { start_pc: 0, line_number: 1 },
    ///         LineNumber { start_pc: 5, line_number: 2 },
    ///     ],
    /// };
    ///
    /// // Display the attribute as a string
    /// let output = line_number_table.to_string();
    /// assert!(output.contains("LineNumberTable"));
    /// assert!(output.contains("start_pc: 0"));
    /// assert!(output.contains("line_number: 1"));
    ///
    /// // Code attributes have special formatting
    /// let code_attribute = Attribute::Code {
    ///     name_index: 1,
    ///     max_stack: 2,
    ///     max_locals: 1,
    ///     code: vec![Instruction::Iconst_1, Instruction::Ireturn],
    ///     exception_table: vec![],
    ///     attributes: vec![],
    /// };
    ///
    /// let output = code_attribute.to_string();
    /// assert!(output.contains("Code:"));
    /// assert!(output.contains("stack=2, locals=1"));
    /// assert!(output.contains("iconst_1"));
    /// assert!(output.contains("ireturn"));
    /// ```
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Module { name_index, module } => f
                .debug_struct("Module")
                .field("name_index", name_index)
                .field("module_name_index", &module.module_name_index)
                .field("flags", &module.flags)
                .field("version_index", &module.version_index)
                .field("requires", &module.requires)
                .field("exports", &module.exports)
                .field("opens", &module.opens)
                .field("uses", &module.uses)
                .field("provides", &module.provides)
                .finish()?,
            Self::Code {
                max_stack,
                max_locals,
                code,
                exception_table,
                attributes,
                ..
            } => {
                writeln!(f, "Code:")?;
                writeln!(f, "  stack={max_stack}, locals={max_locals}")?;

                for (index, instruction) in Instruction::with_offsets(code) {
                    let value = instruction.display_at(index).to_string();
                    let (name, operand) = value.split_once(' ').unwrap_or((value.as_str(), ""));
                    let value = format!("{name:<13} {operand}");
                    writeln!(f, "{index:>6}: {}", value.trim())?;
                }

                if !exception_table.is_empty() {
                    writeln!(f, "  {exception_table:?}")?;
                }

                for attribute in attributes {
                    match attribute {
                        Self::LineNumberTable { line_numbers, .. } => {
                            writeln!(f, "  LineNumberTable:")?;
                            for line_number in line_numbers {
                                let start_pc = line_number.start_pc;
                                let line_number = line_number.line_number;
                                writeln!(f, "    line {line_number}: {start_pc}")?;
                            }
                        }
                        _ => writeln!(f, "{}", indent_lines(&attribute.to_string(), "  "))?,
                    }
                }
            }
            Self::StackMapTable { frames, .. } => {
                writeln!(f, "StackMapTable: number_of_entries = {}", frames.len())?;
                for frame in frames {
                    writeln!(f, "{}", indent_lines(&frame.to_string(), "  "))?;
                }
            }
            _ => write!(f, "{self:?}")?,
        }

        Ok(())
    }
}
