use crate::attributes::ArrayType;
use indexmap::IndexMap;

mod codec;
mod display;
mod metadata;
mod stack_effect;
#[cfg(test)]
mod tests;

/// Separate structure for the `tableswitch` instruction to limit the size of the `Instruction`
/// enum.
///
/// # References
///
/// - [JVMS §6.5.tableswitch](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.tableswitch)
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableSwitch {
    /// Signed byte offset from the opcode of this instruction to the default target.
    pub default: i32,
    pub low: i32,
    pub high: i32,
    /// Signed byte offsets from the opcode of this instruction to each target.
    pub offsets: Vec<i32>,
}

/// Separate structure for the `lookupswitch` instruction to limit the size of the `Instruction`
/// enum.
///
/// # References
///
/// - [JVMS §6.5.lookupswitch](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lookupswitch)
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LookupSwitch {
    /// Signed byte offset from the opcode of this instruction to the default target.
    pub default: i32,
    /// Match-offset pairs with signed byte offsets relative to this instruction's opcode.
    pub pairs: IndexMap<i32, i32>,
}

/// A single JVM bytecode instruction.
///
/// `Instruction` is the in-memory representation of one operation found in the `Code` attribute of
/// a method. Branch operands are signed byte offsets relative to the start of the opcode.
/// Switch operands use the same convention. The `wide` prefix is represented by `_w` variants.
/// Every JVM opcode listed in JVMS §6.5 has exactly one corresponding variant. The
/// mapping from a variant back to its opcode byte is exposed by [`Instruction::code`].
///
/// # References
///
/// - [JVMS §6.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5)
#[expect(non_camel_case_types)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Instruction {
    ///
    /// # References
    /// - [JVMS §6.5.nop](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.nop)
    Nop,
    ///
    /// # References
    /// - [JVMS §6.5.aconst_null](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aconst_null)
    Aconst_null,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_m1,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_0,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_1,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_2,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_3,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_4,
    ///
    /// # References
    /// - [JVMS §6.5.iconst_i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iconst_i)
    Iconst_5,
    ///
    /// # References
    /// - [JVMS §6.5.lconst_l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lconst_l)
    Lconst_0,
    ///
    /// # References
    /// - [JVMS §6.5.lconst_l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lconst_l)
    Lconst_1,
    ///
    /// # References
    /// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
    Fconst_0,
    ///
    /// # References
    /// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
    Fconst_1,
    ///
    /// # References
    /// - [JVMS §6.5.fconst_f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fconst_f)
    Fconst_2,
    ///
    /// # References
    /// - [JVMS §6.5.dconst_d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dconst_d)
    Dconst_0,
    ///
    /// # References
    /// - [JVMS §6.5.dconst_d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dconst_d)
    Dconst_1,
    ///
    /// # References
    /// - [JVMS §6.5.bipush](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.bipush)
    Bipush(i8),
    ///
    /// # References
    /// - [JVMS §6.5.sipush](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.sipush)
    Sipush(i16),
    ///
    /// # References
    /// - [JVMS §6.5.ldc](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc)
    Ldc(u8),
    ///
    /// # References
    /// - [JVMS §6.5.ldc_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc_w)
    Ldc_w(u16),
    ///
    /// # References
    /// - [JVMS §6.5.ldc2_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldc2_w)
    Ldc2_w(u16),
    ///
    /// # References
    /// - [JVMS §6.5.iload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload)
    Iload(u8),
    ///
    /// # References
    /// - [JVMS §6.5.lload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload)
    Lload(u8),
    ///
    /// # References
    /// - [JVMS §6.5.fload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload)
    Fload(u8),
    ///
    /// # References
    /// - [JVMS §6.5.dload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload)
    Dload(u8),
    ///
    /// # References
    /// - [JVMS §6.5.aload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload)
    Aload(u8),
    ///
    /// # References
    /// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
    Iload_0,
    ///
    /// # References
    /// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
    Iload_1,
    ///
    /// # References
    /// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
    Iload_2,
    ///
    /// # References
    /// - [JVMS §6.5.iload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload_n)
    Iload_3,
    ///
    /// # References
    /// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
    Lload_0,
    ///
    /// # References
    /// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
    Lload_1,
    ///
    /// # References
    /// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
    Lload_2,
    ///
    /// # References
    /// - [JVMS §6.5.lload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload_n)
    Lload_3,
    ///
    /// # References
    /// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
    Fload_0,
    ///
    /// # References
    /// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
    Fload_1,
    ///
    /// # References
    /// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
    Fload_2,
    ///
    /// # References
    /// - [JVMS §6.5.fload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload_n)
    Fload_3,
    ///
    /// # References
    /// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
    Dload_0,
    ///
    /// # References
    /// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
    Dload_1,
    ///
    /// # References
    /// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
    Dload_2,
    ///
    /// # References
    /// - [JVMS §6.5.dload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload_n)
    Dload_3,
    ///
    /// # References
    /// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
    Aload_0,
    ///
    /// # References
    /// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
    Aload_1,
    ///
    /// # References
    /// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
    Aload_2,
    ///
    /// # References
    /// - [JVMS §6.5.aload_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload_n)
    Aload_3,
    ///
    /// # References
    /// - [JVMS §6.5.iaload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iaload)
    Iaload,
    ///
    /// # References
    /// - [JVMS §6.5.laload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.laload)
    Laload,
    ///
    /// # References
    /// - [JVMS §6.5.faload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.faload)
    Faload,
    ///
    /// # References
    /// - [JVMS §6.5.daload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.daload)
    Daload,
    ///
    /// # References
    /// - [JVMS §6.5.aaload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aaload)
    Aaload,
    ///
    /// # References
    /// - [JVMS §6.5.baload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.baload)
    Baload,
    ///
    /// # References
    /// - [JVMS §6.5.caload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.caload)
    Caload,
    ///
    /// # References
    /// - [JVMS §6.5.saload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.saload)
    Saload,
    ///
    /// # References
    /// - [JVMS §6.5.istore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore)
    Istore(u8),
    ///
    /// # References
    /// - [JVMS §6.5.lstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore)
    Lstore(u8),
    ///
    /// # References
    /// - [JVMS §6.5.fstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore)
    Fstore(u8),
    ///
    /// # References
    /// - [JVMS §6.5.dstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore)
    Dstore(u8),
    ///
    /// # References
    /// - [JVMS §6.5.astore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore)
    Astore(u8),
    ///
    /// # References
    /// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
    Istore_0,
    ///
    /// # References
    /// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
    Istore_1,
    ///
    /// # References
    /// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
    Istore_2,
    ///
    /// # References
    /// - [JVMS §6.5.istore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore_n)
    Istore_3,
    ///
    /// # References
    /// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
    Lstore_0,
    ///
    /// # References
    /// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
    Lstore_1,
    ///
    /// # References
    /// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
    Lstore_2,
    ///
    /// # References
    /// - [JVMS §6.5.lstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore_n)
    Lstore_3,
    ///
    /// # References
    /// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
    Fstore_0,
    ///
    /// # References
    /// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
    Fstore_1,
    ///
    /// # References
    /// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
    Fstore_2,
    ///
    /// # References
    /// - [JVMS §6.5.fstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore_n)
    Fstore_3,
    ///
    /// # References
    /// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
    Dstore_0,
    ///
    /// # References
    /// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
    Dstore_1,
    ///
    /// # References
    /// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
    Dstore_2,
    ///
    /// # References
    /// - [JVMS §6.5.dstore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore_n)
    Dstore_3,
    ///
    /// # References
    /// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
    Astore_0,
    ///
    /// # References
    /// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
    Astore_1,
    ///
    /// # References
    /// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
    Astore_2,
    ///
    /// # References
    /// - [JVMS §6.5.astore_n](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore_n)
    Astore_3,
    ///
    /// # References
    /// - [JVMS §6.5.iastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iastore)
    Iastore,
    ///
    /// # References
    /// - [JVMS §6.5.lastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lastore)
    Lastore,
    ///
    /// # References
    /// - [JVMS §6.5.fastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fastore)
    Fastore,
    ///
    /// # References
    /// - [JVMS §6.5.dastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dastore)
    Dastore,
    ///
    /// # References
    /// - [JVMS §6.5.aastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aastore)
    Aastore,
    ///
    /// # References
    /// - [JVMS §6.5.bastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.bastore)
    Bastore,
    ///
    /// # References
    /// - [JVMS §6.5.castore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.castore)
    Castore,
    ///
    /// # References
    /// - [JVMS §6.5.sastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.sastore)
    Sastore,
    ///
    /// # References
    /// - [JVMS §6.5.pop](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.pop)
    Pop,
    ///
    /// # References
    /// - [JVMS §6.5.pop2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.pop2)
    Pop2,
    ///
    /// # References
    /// - [JVMS §6.5.dup](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dup)
    Dup,
    ///
    /// # References
    /// - [JVMS §6.5.dup_x1](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dup_x1)
    Dup_x1,
    ///
    /// # References
    /// - [JVMS §6.5.dup_x2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dup_x2)
    Dup_x2,
    ///
    /// # References
    /// - [JVMS §6.5.dup2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dup2)
    Dup2,
    ///
    /// # References
    /// - [JVMS §6.5.dup2_x1](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dup2_x1)
    Dup2_x1,
    ///
    /// # References
    /// - [JVMS §6.5.dup2_x2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dup2_x2)
    Dup2_x2,
    ///
    /// # References
    /// - [JVMS §6.5.swap](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.swap)
    Swap,
    ///
    /// # References
    /// - [JVMS §6.5.iadd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iadd)
    Iadd,
    ///
    /// # References
    /// - [JVMS §6.5.ladd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ladd)
    Ladd,
    ///
    /// # References
    /// - [JVMS §6.5.fadd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fadd)
    Fadd,
    ///
    /// # References
    /// - [JVMS §6.5.dadd](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dadd)
    Dadd,
    ///
    /// # References
    /// - [JVMS §6.5.isub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.isub)
    Isub,
    ///
    /// # References
    /// - [JVMS §6.5.lsub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lsub)
    Lsub,
    ///
    /// # References
    /// - [JVMS §6.5.fsub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fsub)
    Fsub,
    ///
    /// # References
    /// - [JVMS §6.5.dsub](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dsub)
    Dsub,
    ///
    /// # References
    /// - [JVMS §6.5.imul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.imul)
    Imul,
    ///
    /// # References
    /// - [JVMS §6.5.lmul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lmul)
    Lmul,
    ///
    /// # References
    /// - [JVMS §6.5.fmul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fmul)
    Fmul,
    ///
    /// # References
    /// - [JVMS §6.5.dmul](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dmul)
    Dmul,
    ///
    /// # References
    /// - [JVMS §6.5.idiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.idiv)
    Idiv,
    ///
    /// # References
    /// - [JVMS §6.5.ldiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ldiv)
    Ldiv,
    ///
    /// # References
    /// - [JVMS §6.5.fdiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fdiv)
    Fdiv,
    ///
    /// # References
    /// - [JVMS §6.5.ddiv](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ddiv)
    Ddiv,
    ///
    /// # References
    /// - [JVMS §6.5.irem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.irem)
    Irem,
    ///
    /// # References
    /// - [JVMS §6.5.lrem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lrem)
    Lrem,
    ///
    /// # References
    /// - [JVMS §6.5.frem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.frem)
    Frem,
    ///
    /// # References
    /// - [JVMS §6.5.drem](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.drem)
    Drem,
    ///
    /// # References
    /// - [JVMS §6.5.ineg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ineg)
    Ineg,
    ///
    /// # References
    /// - [JVMS §6.5.lneg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lneg)
    Lneg,
    ///
    /// # References
    /// - [JVMS §6.5.fneg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fneg)
    Fneg,
    ///
    /// # References
    /// - [JVMS §6.5.dneg](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dneg)
    Dneg,
    ///
    /// # References
    /// - [JVMS §6.5.ishl](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ishl)
    Ishl,
    ///
    /// # References
    /// - [JVMS §6.5.lshl](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lshl)
    Lshl,
    ///
    /// # References
    /// - [JVMS §6.5.ishr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ishr)
    Ishr,
    ///
    /// # References
    /// - [JVMS §6.5.lshr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lshr)
    Lshr,
    ///
    /// # References
    /// - [JVMS §6.5.iushr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iushr)
    Iushr,
    ///
    /// # References
    /// - [JVMS §6.5.lushr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lushr)
    Lushr,
    ///
    /// # References
    /// - [JVMS §6.5.iand](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iand)
    Iand,
    ///
    /// # References
    /// - [JVMS §6.5.land](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.land)
    Land,
    ///
    /// # References
    /// - [JVMS §6.5.ior](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ior)
    Ior,
    ///
    /// # References
    /// - [JVMS §6.5.lor](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lor)
    Lor,
    ///
    /// # References
    /// - [JVMS §6.5.ixor](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ixor)
    Ixor,
    ///
    /// # References
    /// - [JVMS §6.5.lxor](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lxor)
    Lxor,
    ///
    /// # References
    /// - [JVMS §6.5.iinc](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iinc)
    Iinc(u8, i8),
    ///
    /// # References
    /// - [JVMS §6.5.i2l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.i2l)
    I2l,
    ///
    /// # References
    /// - [JVMS §6.5.i2f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.i2f)
    I2f,
    ///
    /// # References
    /// - [JVMS §6.5.i2d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.i2d)
    I2d,
    ///
    /// # References
    /// - [JVMS §6.5.l2i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.l2i)
    L2i,
    ///
    /// # References
    /// - [JVMS §6.5.l2f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.l2f)
    L2f,
    ///
    /// # References
    /// - [JVMS §6.5.l2d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.l2d)
    L2d,
    ///
    /// # References
    /// - [JVMS §6.5.f2i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.f2i)
    F2i,
    ///
    /// # References
    /// - [JVMS §6.5.f2l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.f2l)
    F2l,
    ///
    /// # References
    /// - [JVMS §6.5.f2d](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.f2d)
    F2d,
    ///
    /// # References
    /// - [JVMS §6.5.d2i](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.d2i)
    D2i,
    ///
    /// # References
    /// - [JVMS §6.5.d2l](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.d2l)
    D2l,
    ///
    /// # References
    /// - [JVMS §6.5.d2f](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.d2f)
    D2f,
    ///
    /// # References
    /// - [JVMS §6.5.i2b](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.i2b)
    I2b,
    ///
    /// # References
    /// - [JVMS §6.5.i2c](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.i2c)
    I2c,
    ///
    /// # References
    /// - [JVMS §6.5.i2s](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.i2s)
    I2s,
    ///
    /// # References
    /// - [JVMS §6.5.lcmp](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lcmp)
    Lcmp,
    ///
    /// # References
    /// - [JVMS §6.5.fcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fcmp_op)
    Fcmpl,
    ///
    /// # References
    /// - [JVMS §6.5.fcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fcmp_op)
    Fcmpg,
    ///
    /// # References
    /// - [JVMS §6.5.dcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dcmp_op)
    Dcmpl,
    ///
    /// # References
    /// - [JVMS §6.5.dcmp_op](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dcmp_op)
    Dcmpg,
    /// Branch if integer comparison with zero succeeds (`value == 0`).
    ///
    /// # References
    /// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
    Ifeq(i16),
    /// Branch if integer comparison with zero succeeds (`value != 0`).
    ///
    /// # References
    /// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
    Ifne(i16),
    /// Branch if integer comparison with zero succeeds (`value < 0`).
    ///
    /// # References
    /// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
    Iflt(i16),
    /// Branch if integer comparison with zero succeeds (`value >= 0`).
    ///
    /// # References
    /// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
    Ifge(i16),
    /// Branch if integer comparison with zero succeeds (`value > 0`).
    ///
    /// # References
    /// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
    Ifgt(i16),
    /// Branch if integer comparison with zero succeeds (`value <= 0`).
    ///
    /// # References
    /// - [JVMS §6.5.if_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_cond)
    Ifle(i16),
    /// Branch if two integers compare equal (`value1 == value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
    If_icmpeq(i16),
    /// Branch if two integers compare not equal (`value1 != value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
    If_icmpne(i16),
    /// Branch if two integers compare less than (`value1 < value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
    If_icmplt(i16),
    /// Branch if two integers compare greater than or equal (`value1 >= value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
    If_icmpge(i16),
    /// Branch if two integers compare greater than (`value1 > value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
    If_icmpgt(i16),
    /// Branch if two integers compare less than or equal (`value1 <= value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_icmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_icmp_cond)
    If_icmple(i16),
    /// Branch if two reference values compare equal (`value1 == value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_acmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_acmp_cond)
    If_acmpeq(i16),
    /// Branch if two reference values compare not equal (`value1 != value2`).
    ///
    /// # References
    /// - [JVMS §6.5.if_acmp_cond](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.if_acmp_cond)
    If_acmpne(i16),
    /// Branch unconditionally to a target instruction.
    ///
    /// # References
    /// - [JVMS §6.5.goto](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.goto)
    Goto(i16),
    /// Jump to a subroutine and push the return address.
    ///
    /// # References
    /// - [JVMS §6.5.jsr](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.jsr)
    Jsr(i16),
    ///
    /// # References
    /// - [JVMS §6.5.ret](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ret)
    Ret(u8),
    /// Access jump table by index and jump.
    ///
    /// # References
    /// - [JVMS §6.5.tableswitch](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.tableswitch)
    Tableswitch(Box<TableSwitch>),
    /// Access jump table by key match and jump.
    ///
    /// # References
    /// - [JVMS §6.5.lookupswitch](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lookupswitch)
    Lookupswitch(Box<LookupSwitch>),
    ///
    /// # References
    /// - [JVMS §6.5.ireturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ireturn)
    Ireturn,
    ///
    /// # References
    /// - [JVMS §6.5.lreturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lreturn)
    Lreturn,
    ///
    /// # References
    /// - [JVMS §6.5.freturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.freturn)
    Freturn,
    ///
    /// # References
    /// - [JVMS §6.5.dreturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dreturn)
    Dreturn,
    ///
    /// # References
    /// - [JVMS §6.5.areturn](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.areturn)
    Areturn,
    ///
    /// # References
    /// - [JVMS §6.5.return](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.return)
    Return,
    ///
    /// # References
    /// - [JVMS §6.5.getstatic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.getstatic)
    Getstatic(u16),
    ///
    /// # References
    /// - [JVMS §6.5.putstatic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.putstatic)
    Putstatic(u16),
    ///
    /// # References
    /// - [JVMS §6.5.getfield](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.getfield)
    Getfield(u16),
    ///
    /// # References
    /// - [JVMS §6.5.putfield](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.putfield)
    Putfield(u16),
    ///
    /// # References
    /// - [JVMS §6.5.invokevirtual](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokevirtual)
    Invokevirtual(u16),
    ///
    /// # References
    /// - [JVMS §6.5.invokespecial](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokespecial)
    Invokespecial(u16),
    ///
    /// # References
    /// - [JVMS §6.5.invokestatic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokestatic)
    Invokestatic(u16),
    ///
    /// # References
    /// - [JVMS §6.5.invokeinterface](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokeinterface)
    Invokeinterface(u16, u8),
    /// Not implemented. Usage results in a panic.
    ///
    /// # References
    /// - [JVMS §6.5.invokedynamic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokedynamic)
    Invokedynamic(u16),
    ///
    /// # References
    /// - [JVMS §6.5.new](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.new)
    New(u16),
    ///
    /// # References
    /// - [JVMS §6.5.newarray](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.newarray)
    Newarray(ArrayType),
    ///
    /// # References
    /// - [JVMS §6.5.anewarray](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.anewarray)
    Anewarray(u16),
    ///
    /// # References
    /// - [JVMS §6.5.arraylength](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.arraylength)
    Arraylength,
    ///
    /// # References
    /// - [JVMS §6.5.athrow](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.athrow)
    Athrow,
    ///
    /// # References
    /// - [JVMS §6.5.checkcast](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.checkcast)
    Checkcast(u16),
    ///
    /// # References
    /// - [JVMS §6.5.instanceof](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.instanceof)
    Instanceof(u16),
    /// Not implemented. No-op.
    ///
    /// # References
    /// - [JVMS §6.5.monitorenter](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.monitorenter)
    Monitorenter,
    /// Not implemented. No-op.
    ///
    /// # References
    /// - [JVMS §6.5.monitorexit](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.monitorexit)
    Monitorexit,
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    Wide,
    ///
    /// # References
    /// - [JVMS §6.5.multianewarray](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.multianewarray)
    Multianewarray(u16, u8),
    /// Branch if reference is `null`.
    ///
    /// # References
    /// - [JVMS §6.5.ifnull](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ifnull)
    Ifnull(i16),
    /// Branch if reference is not `null`.
    ///
    /// # References
    /// - [JVMS §6.5.ifnonnull](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ifnonnull)
    Ifnonnull(i16),
    /// Branch unconditionally using a signed 32-bit byte offset.
    ///
    /// # References
    /// - [JVMS §6.5.goto_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.goto_w)
    Goto_w(i32),
    /// Jump to a subroutine using a signed 32-bit byte offset and push the return address.
    ///
    /// # References
    /// - [JVMS §6.5.jsr_w](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.jsr_w)
    Jsr_w(i32),
    /// Breakpoint is reserved for debugging and implementation dependent operations.
    /// Not implemented. No-op.
    ///
    /// # References
    /// - [JVMS §6.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.2)
    Breakpoint,
    /// Impdep1 is reserved for debugging and implementation dependent operations.
    /// Not implemented. No-op.
    ///
    /// # References
    /// - [JVMS §6.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.2)
    Impdep1,
    /// Impdep2 is reserved for debugging and implementation dependent operations.
    /// Not implemented. No-op.
    ///
    /// # References
    /// - [JVMS §6.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.2)
    Impdep2,
    /// Virtual instruction that represents wide version of `iload`. This instruction is not part of
    /// the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.iload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload)
    Iload_w(u16),
    /// Virtual instruction that represents wide version of `lload`. This instruction is not part of
    /// the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.lload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload)
    Lload_w(u16),
    /// Virtual instruction that represents wide version of `fload`. This instruction is not part of
    /// the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.fload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload)
    Fload_w(u16),
    /// Virtual instruction that represents wide version of `dload`. This instruction is not part of
    /// the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.dload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload)
    Dload_w(u16),
    /// Virtual instruction that represents wide version of `aload`. This instruction is not part of
    /// the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.aload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload)
    Aload_w(u16),
    /// Virtual instruction that represents wide version of `istore`. This instruction is not part
    /// of the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.istore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore)
    Istore_w(u16),
    /// Virtual instruction that represents wide version of `lstore`. This instruction is not part
    /// of the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.lstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore)
    Lstore_w(u16),
    /// Virtual instruction that represents wide version of `fstore`. This instruction is not part
    /// of the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.fstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore)
    Fstore_w(u16),
    /// Virtual instruction that represents wide version of `dstore`. This instruction is not part
    /// of the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.dstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore)
    Dstore_w(u16),
    /// Virtual instruction that represents wide version of `astore`. This instruction is not part
    /// of the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.astore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore)
    Astore_w(u16),
    /// Virtual instruction that represents wide version of `iinc`. This instruction is not part
    /// of the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.iinc](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iinc)
    Iinc_w(u16, i16),
    /// Virtual instruction that represents wide version of `ret`. This instruction is not part of
    /// the JVM specification, it is used internally to efficiently represent wide instructions.
    ///
    /// # References
    /// - [JVMS §6.5.wide](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.wide)
    /// - [JVMS §6.5.ret](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.ret)
    Ret_w(u16),
}
