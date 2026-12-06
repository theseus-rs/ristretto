use super::Instruction;
use crate::ConstantPool;
use crate::error::{Error, Result};
use indexmap::IndexMap;

impl Instruction {
    /// Signed byte displacements of all explicit branch targets, including switch defaults.
    pub fn branch_offsets(&self) -> impl Iterator<Item = i32> + '_ {
        let (target, offsets, pairs): (Option<i32>, &[i32], Option<&IndexMap<i32, i32>>) =
            match self {
                Self::Ifeq(offset)
                | Self::Ifne(offset)
                | Self::Iflt(offset)
                | Self::Ifge(offset)
                | Self::Ifgt(offset)
                | Self::Ifle(offset)
                | Self::If_icmpeq(offset)
                | Self::If_icmpne(offset)
                | Self::If_icmplt(offset)
                | Self::If_icmpge(offset)
                | Self::If_icmpgt(offset)
                | Self::If_icmple(offset)
                | Self::If_acmpeq(offset)
                | Self::If_acmpne(offset)
                | Self::Goto(offset)
                | Self::Jsr(offset)
                | Self::Ifnull(offset)
                | Self::Ifnonnull(offset) => (Some(i32::from(*offset)), &[], None),
                Self::Goto_w(offset) | Self::Jsr_w(offset) => (Some(*offset), &[], None),
                Self::Tableswitch(table) => (Some(table.default), &table.offsets, None),
                Self::Lookupswitch(table) => (Some(table.default), &[], Some(&table.pairs)),
                _ => (None, &[], None),
            };
        target
            .into_iter()
            .chain(offsets.iter().copied())
            .chain(pairs.into_iter().flat_map(|pairs| pairs.values().copied()))
    }

    /// Number of encoded bytes, including switch alignment at `byte_offset`.
    #[must_use]
    pub fn byte_len(&self, byte_offset: usize) -> usize {
        match self {
            Self::Tableswitch(table) => 1 + (3 - byte_offset % 4) + 12 + 4 * table.offsets.len(),
            Self::Lookupswitch(table) => 1 + (3 - byte_offset % 4) + 8 + 8 * table.pairs.len(),
            Self::Iinc_w(..) => 6,
            Self::Iload_w(..)
            | Self::Lload_w(..)
            | Self::Fload_w(..)
            | Self::Dload_w(..)
            | Self::Aload_w(..)
            | Self::Istore_w(..)
            | Self::Lstore_w(..)
            | Self::Fstore_w(..)
            | Self::Dstore_w(..)
            | Self::Astore_w(..)
            | Self::Ret_w(..) => 4,
            _ => match self.code() {
                16 | 18 | 21..=25 | 54..=58 | 169 | 188 => 2,
                17 | 19 | 20 | 132 | 153..=168 | 178..=184 | 187 | 189 | 192 | 193 | 198 | 199 => 3,
                197 => 4,
                185 | 186 | 200 | 201 => 5,
                _ => 1,
            },
        }
    }

    /// Iterate over instructions and their JVM bytecode offsets.
    pub fn with_offsets(code: &[Self]) -> impl Iterator<Item = (usize, &Self)> {
        code.iter().scan(0, |offset, instruction| {
            let position = *offset;
            *offset += instruction.byte_len(position);
            Some((position, instruction))
        })
    }

    /// Return the code for the instruction element.
    #[expect(clippy::match_same_arms)]
    #[expect(clippy::too_many_lines)]
    #[must_use]
    pub fn code(&self) -> u8 {
        match self {
            Self::Nop => 0,                   // 0x00
            Self::Aconst_null => 1,           // 0x01
            Self::Iconst_m1 => 2,             // 0x02
            Self::Iconst_0 => 3,              // 0x03
            Self::Iconst_1 => 4,              // 0x04
            Self::Iconst_2 => 5,              // 0x05
            Self::Iconst_3 => 6,              // 0x06
            Self::Iconst_4 => 7,              // 0x07
            Self::Iconst_5 => 8,              // 0x08
            Self::Lconst_0 => 9,              // 0x09
            Self::Lconst_1 => 10,             // 0x0a
            Self::Fconst_0 => 11,             // 0x0b
            Self::Fconst_1 => 12,             // 0x0c
            Self::Fconst_2 => 13,             // 0x0d
            Self::Dconst_0 => 14,             // 0x0e
            Self::Dconst_1 => 15,             // 0x0f
            Self::Bipush(..) => 16,           // 0x10
            Self::Sipush(..) => 17,           // 0x11
            Self::Ldc(..) => 18,              // 0x12
            Self::Ldc_w(..) => 19,            // 0x13
            Self::Ldc2_w(..) => 20,           // 0x14
            Self::Iload(..) => 21,            // 0x15
            Self::Lload(..) => 22,            // 0x16
            Self::Fload(..) => 23,            // 0x17
            Self::Dload(..) => 24,            // 0x18
            Self::Aload(..) => 25,            // 0x19
            Self::Iload_0 => 26,              // 0x1a
            Self::Iload_1 => 27,              // 0x1b
            Self::Iload_2 => 28,              // 0x1c
            Self::Iload_3 => 29,              // 0x1d
            Self::Lload_0 => 30,              // 0x1e
            Self::Lload_1 => 31,              // 0x1f
            Self::Lload_2 => 32,              // 0x20
            Self::Lload_3 => 33,              // 0x21
            Self::Fload_0 => 34,              // 0x22
            Self::Fload_1 => 35,              // 0x23
            Self::Fload_2 => 36,              // 0x24
            Self::Fload_3 => 37,              // 0x25
            Self::Dload_0 => 38,              // 0x26
            Self::Dload_1 => 39,              // 0x27
            Self::Dload_2 => 40,              // 0x28
            Self::Dload_3 => 41,              // 0x29
            Self::Aload_0 => 42,              // 0x2a
            Self::Aload_1 => 43,              // 0x2b
            Self::Aload_2 => 44,              // 0x2c
            Self::Aload_3 => 45,              // 0x2d
            Self::Iaload => 46,               // 0x2e
            Self::Laload => 47,               // 0x2f
            Self::Faload => 48,               // 0x30
            Self::Daload => 49,               // 0x31
            Self::Aaload => 50,               // 0x32
            Self::Baload => 51,               // 0x33
            Self::Caload => 52,               // 0x34
            Self::Saload => 53,               // 0x35
            Self::Istore(..) => 54,           // 0x36
            Self::Lstore(..) => 55,           // 0x37
            Self::Fstore(..) => 56,           // 0x38
            Self::Dstore(..) => 57,           // 0x39
            Self::Astore(..) => 58,           // 0x3a
            Self::Istore_0 => 59,             // 0x3b
            Self::Istore_1 => 60,             // 0x3c
            Self::Istore_2 => 61,             // 0x3d
            Self::Istore_3 => 62,             // 0x3e
            Self::Lstore_0 => 63,             // 0x3f
            Self::Lstore_1 => 64,             // 0x40
            Self::Lstore_2 => 65,             // 0x41
            Self::Lstore_3 => 66,             // 0x42
            Self::Fstore_0 => 67,             // 0x43
            Self::Fstore_1 => 68,             // 0x44
            Self::Fstore_2 => 69,             // 0x45
            Self::Fstore_3 => 70,             // 0x46
            Self::Dstore_0 => 71,             // 0x47
            Self::Dstore_1 => 72,             // 0x48
            Self::Dstore_2 => 73,             // 0x49
            Self::Dstore_3 => 74,             // 0x4a
            Self::Astore_0 => 75,             // 0x4b
            Self::Astore_1 => 76,             // 0x4c
            Self::Astore_2 => 77,             // 0x4d
            Self::Astore_3 => 78,             // 0x4e
            Self::Iastore => 79,              // 0x4f
            Self::Lastore => 80,              // 0x50
            Self::Fastore => 81,              // 0x51
            Self::Dastore => 82,              // 0x52
            Self::Aastore => 83,              // 0x53
            Self::Bastore => 84,              // 0x54
            Self::Castore => 85,              // 0x55
            Self::Sastore => 86,              // 0x56
            Self::Pop => 87,                  // 0x57
            Self::Pop2 => 88,                 // 0x58
            Self::Dup => 89,                  // 0x59
            Self::Dup_x1 => 90,               // 0x5a
            Self::Dup_x2 => 91,               // 0x5b
            Self::Dup2 => 92,                 // 0x5c
            Self::Dup2_x1 => 93,              // 0x5d
            Self::Dup2_x2 => 94,              // 0x5e
            Self::Swap => 95,                 // 0x5f
            Self::Iadd => 96,                 // 0x60
            Self::Ladd => 97,                 // 0x61
            Self::Fadd => 98,                 // 0x62
            Self::Dadd => 99,                 // 0x63
            Self::Isub => 100,                // 0x64
            Self::Lsub => 101,                // 0x65
            Self::Fsub => 102,                // 0x66
            Self::Dsub => 103,                // 0x67
            Self::Imul => 104,                // 0x68
            Self::Lmul => 105,                // 0x69
            Self::Fmul => 106,                // 0x6a
            Self::Dmul => 107,                // 0x6b
            Self::Idiv => 108,                // 0x6c
            Self::Ldiv => 109,                // 0x6d
            Self::Fdiv => 110,                // 0x6e
            Self::Ddiv => 111,                // 0x6f
            Self::Irem => 112,                // 0x70
            Self::Lrem => 113,                // 0x71
            Self::Frem => 114,                // 0x72
            Self::Drem => 115,                // 0x73
            Self::Ineg => 116,                // 0x74
            Self::Lneg => 117,                // 0x75
            Self::Fneg => 118,                // 0x76
            Self::Dneg => 119,                // 0x77
            Self::Ishl => 120,                // 0x78
            Self::Lshl => 121,                // 0x79
            Self::Ishr => 122,                // 0x7a
            Self::Lshr => 123,                // 0x7b
            Self::Iushr => 124,               // 0x7c
            Self::Lushr => 125,               // 0x7d
            Self::Iand => 126,                // 0x7e
            Self::Land => 127,                // 0x7f
            Self::Ior => 128,                 // 0x80
            Self::Lor => 129,                 // 0x81
            Self::Ixor => 130,                // 0x82
            Self::Lxor => 131,                // 0x83
            Self::Iinc(..) => 132,            // 0x84
            Self::I2l => 133,                 // 0x85
            Self::I2f => 134,                 // 0x86
            Self::I2d => 135,                 // 0x87
            Self::L2i => 136,                 // 0x88
            Self::L2f => 137,                 // 0x89
            Self::L2d => 138,                 // 0x8a
            Self::F2i => 139,                 // 0x8b
            Self::F2l => 140,                 // 0x8c
            Self::F2d => 141,                 // 0x8d
            Self::D2i => 142,                 // 0x8e
            Self::D2l => 143,                 // 0x8f
            Self::D2f => 144,                 // 0x90
            Self::I2b => 145,                 // 0x91
            Self::I2c => 146,                 // 0x92
            Self::I2s => 147,                 // 0x93
            Self::Lcmp => 148,                // 0x94
            Self::Fcmpl => 149,               // 0x95
            Self::Fcmpg => 150,               // 0x96
            Self::Dcmpl => 151,               // 0x97
            Self::Dcmpg => 152,               // 0x98
            Self::Ifeq(..) => 153,            // 0x99
            Self::Ifne(..) => 154,            // 0x9a
            Self::Iflt(..) => 155,            // 0x9b
            Self::Ifge(..) => 156,            // 0x9c
            Self::Ifgt(..) => 157,            // 0x9d
            Self::Ifle(..) => 158,            // 0x9e
            Self::If_icmpeq(..) => 159,       // 0x9f
            Self::If_icmpne(..) => 160,       // 0xa0
            Self::If_icmplt(..) => 161,       // 0xa1
            Self::If_icmpge(..) => 162,       // 0xa2
            Self::If_icmpgt(..) => 163,       // 0xa3
            Self::If_icmple(..) => 164,       // 0xa4
            Self::If_acmpeq(..) => 165,       // 0xa5
            Self::If_acmpne(..) => 166,       // 0xa6
            Self::Goto(..) => 167,            // 0xa7
            Self::Jsr(..) => 168,             // 0xa8
            Self::Ret(..) => 169,             // 0xa9
            Self::Tableswitch { .. } => 170,  // 0xaa
            Self::Lookupswitch { .. } => 171, // 0xab
            Self::Ireturn => 172,             // 0xac
            Self::Lreturn => 173,             // 0xad
            Self::Freturn => 174,             // 0xae
            Self::Dreturn => 175,             // 0xaf
            Self::Areturn => 176,             // 0xb0
            Self::Return => 177,              // 0xb1
            Self::Getstatic(..) => 178,       // 0xb2
            Self::Putstatic(..) => 179,       // 0xb3
            Self::Getfield(..) => 180,        // 0xb4
            Self::Putfield(..) => 181,        // 0xb5
            Self::Invokevirtual(..) => 182,   // 0xb6
            Self::Invokespecial(..) => 183,   // 0xb7
            Self::Invokestatic(..) => 184,    // 0xb8
            Self::Invokeinterface(..) => 185, // 0xb9
            Self::Invokedynamic(..) => 186,   // 0xba
            Self::New(..) => 187,             // 0xbb
            Self::Newarray(..) => 188,        // 0xbc
            Self::Anewarray(..) => 189,       // 0xbd
            Self::Arraylength => 190,         // 0xbe
            Self::Athrow => 191,              // 0xbf
            Self::Checkcast(..) => 192,       // 0xc0
            Self::Instanceof(..) => 193,      // 0xc1
            Self::Monitorenter => 194,        // 0xc2
            Self::Monitorexit => 195,         // 0xc3
            Self::Wide => 196,                // 0xc4
            Self::Multianewarray(..) => 197,  // 0xc5
            Self::Ifnull(..) => 198,          // 0xc6
            Self::Ifnonnull(..) => 199,       // 0xc7
            Self::Goto_w(..) => 200,          // 0xc8
            Self::Jsr_w(..) => 201,           // 0xc9
            Self::Breakpoint => 202,          // 0xca
            Self::Impdep1 => 254,             // 0xfe
            Self::Impdep2 => 255,             // 0xff
            // Wide instructions
            Self::Iload_w(..) => 196,  // 0xc4
            Self::Lload_w(..) => 196,  // 0xc4
            Self::Fload_w(..) => 196,  // 0xc4
            Self::Dload_w(..) => 196,  // 0xc4
            Self::Aload_w(..) => 196,  // 0xc4
            Self::Istore_w(..) => 196, // 0xc4
            Self::Lstore_w(..) => 196, // 0xc4
            Self::Fstore_w(..) => 196, // 0xc4
            Self::Dstore_w(..) => 196, // 0xc4
            Self::Astore_w(..) => 196, // 0xc4
            Self::Iinc_w(..) => 196,   // 0xc4
            Self::Ret_w(..) => 196,    // 0xc4
        }
    }

    /// Returns the change in operand stack depth, measured in JVM slots.
    /// `long` and `double` occupy two slots; all other values occupy one.
    /// For returns, this counts the consumed return value only: the current
    /// execution path ends and its remaining stack is discarded.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid referenced descriptors or operands, reserved
    /// opcodes, a standalone `wide`, or `athrow`. The latter clears the operand
    /// stack and transfers control, so it has no context-independent delta.
    /// Use [`crate::attributes::MaxStack`] to analyze control flow and exception handlers.
    pub fn stack_delta(&self, constant_pool: &ConstantPool<'_>) -> Result<i16> {
        if matches!(self, Self::Athrow) {
            return Err(Error::InvalidStackEffect(self.code()));
        }
        let (consumed, produced) = self.stack_effect(constant_pool)?;
        Ok(i16::try_from(produced)? - i16::try_from(consumed)?)
    }

    /// Return the max locals index utilized by the instruction references. This is useful for
    /// calculating the maximum locals size required for a method.
    ///
    /// # Errors
    ///
    /// Returns an error if the accessed slots cannot fit in the JVM's `u16`
    /// `max_locals` count. The largest usable index is therefore 65534.
    #[expect(clippy::match_same_arms)]
    pub fn max_locals_index(&self) -> Result<Option<u16>> {
        let index = match self {
            Self::Iload(index)
            | Self::Istore(index)
            | Self::Fload(index)
            | Self::Fstore(index)
            | Self::Aload(index)
            | Self::Astore(index)
            | Self::Iinc(index, ..)
            | Self::Ret(index) => Some(u16::from(*index)),
            Self::Lload(index) | Self::Lstore(index) | Self::Dload(index) | Self::Dstore(index) => {
                Some(u16::from(*index) + 1)
            }
            Self::Iload_0
            | Self::Istore_0
            | Self::Fload_0
            | Self::Fstore_0
            | Self::Aload_0
            | Self::Astore_0 => Some(0),
            Self::Dload_0 | Self::Lload_0 | Self::Lstore_0 | Self::Dstore_0 => Some(1),
            Self::Iload_1
            | Self::Istore_1
            | Self::Fload_1
            | Self::Fstore_1
            | Self::Aload_1
            | Self::Astore_1 => Some(1),
            Self::Lload_1 | Self::Lstore_1 | Self::Dload_1 | Self::Dstore_1 => Some(2),
            Self::Iload_2
            | Self::Istore_2
            | Self::Fload_2
            | Self::Fstore_2
            | Self::Aload_2
            | Self::Astore_2 => Some(2),
            Self::Lload_2 | Self::Lstore_2 | Self::Dload_2 | Self::Dstore_2 => Some(3),
            Self::Iload_3
            | Self::Istore_3
            | Self::Fload_3
            | Self::Fstore_3
            | Self::Aload_3
            | Self::Astore_3 => Some(3),
            Self::Lload_3 | Self::Lstore_3 | Self::Dload_3 | Self::Dstore_3 => Some(4),
            // Wide instructions
            Self::Iload_w(index)
            | Self::Istore_w(index)
            | Self::Fload_w(index)
            | Self::Fstore_w(index)
            | Self::Aload_w(index)
            | Self::Astore_w(index)
            | Self::Iinc_w(index, ..)
            | Self::Ret_w(index) => Some(u16::try_from(u32::from(*index) + 1)? - 1),
            Self::Lload_w(index)
            | Self::Lstore_w(index)
            | Self::Dload_w(index)
            | Self::Dstore_w(index) => Some(u16::try_from(u32::from(*index) + 2)? - 1),
            _ => None,
        };
        Ok(index)
    }
}
