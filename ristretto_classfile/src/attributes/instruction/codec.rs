use super::{Instruction, LookupSwitch, TableSwitch};
use crate::attributes::ArrayType;
use crate::byte_reader::ByteReader;
use crate::error::Error::{InvalidInstruction, InvalidWideInstruction};
use crate::error::Result;
use byteorder::{BigEndian, WriteBytesExt};
use indexmap::IndexMap;
use std::io::Cursor;

impl Instruction {
    /// Encode a complete code array without changing branch operands.
    ///
    /// # Errors
    /// Returns an error if an instruction cannot be encoded.
    pub fn encode(code: &[Self]) -> Result<Vec<u8>> {
        let mut bytes = Cursor::new(Vec::with_capacity(code.len().saturating_mul(2)));
        for instruction in code {
            instruction.to_bytes(&mut bytes)?;
        }
        Ok(bytes.into_inner())
    }

    /// Decode a complete code array, preserving signed byte offsets.
    ///
    /// # Errors
    /// Returns an error for invalid or truncated instructions.
    pub fn decode(code: &[u8]) -> Result<Vec<Self>> {
        let mut reader = ByteReader::new(code);
        let mut instructions = Vec::with_capacity(code.len() / 2);
        while reader.remaining() != 0 {
            instructions.push(Self::from_bytes(&mut reader)?);
        }
        Ok(instructions)
    }

    /// Deserialize the `Instruction` from bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the instruction is invalid.
    #[expect(clippy::too_many_lines)]
    pub fn from_bytes(bytes: &mut ByteReader<'_>) -> Result<Self> {
        let code = bytes.read_u8()?;

        let instruction = match code {
            0 => Self::Nop,
            1 => Self::Aconst_null,
            2 => Self::Iconst_m1,
            3 => Self::Iconst_0,
            4 => Self::Iconst_1,
            5 => Self::Iconst_2,
            6 => Self::Iconst_3,
            7 => Self::Iconst_4,
            8 => Self::Iconst_5,
            9 => Self::Lconst_0,
            10 => Self::Lconst_1,
            11 => Self::Fconst_0,
            12 => Self::Fconst_1,
            13 => Self::Fconst_2,
            14 => Self::Dconst_0,
            15 => Self::Dconst_1,
            16 => Self::Bipush(bytes.read_i8()?),
            17 => Self::Sipush(bytes.read_i16()?),
            18 => Self::Ldc(bytes.read_u8()?),
            19 => Self::Ldc_w(bytes.read_u16()?),
            20 => Self::Ldc2_w(bytes.read_u16()?),
            21 => Self::Iload(bytes.read_u8()?),
            22 => Self::Lload(bytes.read_u8()?),
            23 => Self::Fload(bytes.read_u8()?),
            24 => Self::Dload(bytes.read_u8()?),
            25 => Self::Aload(bytes.read_u8()?),
            26 => Self::Iload_0,
            27 => Self::Iload_1,
            28 => Self::Iload_2,
            29 => Self::Iload_3,
            30 => Self::Lload_0,
            31 => Self::Lload_1,
            32 => Self::Lload_2,
            33 => Self::Lload_3,
            34 => Self::Fload_0,
            35 => Self::Fload_1,
            36 => Self::Fload_2,
            37 => Self::Fload_3,
            38 => Self::Dload_0,
            39 => Self::Dload_1,
            40 => Self::Dload_2,
            41 => Self::Dload_3,
            42 => Self::Aload_0,
            43 => Self::Aload_1,
            44 => Self::Aload_2,
            45 => Self::Aload_3,
            46 => Self::Iaload,
            47 => Self::Laload,
            48 => Self::Faload,
            49 => Self::Daload,
            50 => Self::Aaload,
            51 => Self::Baload,
            52 => Self::Caload,
            53 => Self::Saload,
            54 => Self::Istore(bytes.read_u8()?),
            55 => Self::Lstore(bytes.read_u8()?),
            56 => Self::Fstore(bytes.read_u8()?),
            57 => Self::Dstore(bytes.read_u8()?),
            58 => Self::Astore(bytes.read_u8()?),
            59 => Self::Istore_0,
            60 => Self::Istore_1,
            61 => Self::Istore_2,
            62 => Self::Istore_3,
            63 => Self::Lstore_0,
            64 => Self::Lstore_1,
            65 => Self::Lstore_2,
            66 => Self::Lstore_3,
            67 => Self::Fstore_0,
            68 => Self::Fstore_1,
            69 => Self::Fstore_2,
            70 => Self::Fstore_3,
            71 => Self::Dstore_0,
            72 => Self::Dstore_1,
            73 => Self::Dstore_2,
            74 => Self::Dstore_3,
            75 => Self::Astore_0,
            76 => Self::Astore_1,
            77 => Self::Astore_2,
            78 => Self::Astore_3,
            79 => Self::Iastore,
            80 => Self::Lastore,
            81 => Self::Fastore,
            82 => Self::Dastore,
            83 => Self::Aastore,
            84 => Self::Bastore,
            85 => Self::Castore,
            86 => Self::Sastore,
            87 => Self::Pop,
            88 => Self::Pop2,
            89 => Self::Dup,
            90 => Self::Dup_x1,
            91 => Self::Dup_x2,
            92 => Self::Dup2,
            93 => Self::Dup2_x1,
            94 => Self::Dup2_x2,
            95 => Self::Swap,
            96 => Self::Iadd,
            97 => Self::Ladd,
            98 => Self::Fadd,
            99 => Self::Dadd,
            100 => Self::Isub,
            101 => Self::Lsub,
            102 => Self::Fsub,
            103 => Self::Dsub,
            104 => Self::Imul,
            105 => Self::Lmul,
            106 => Self::Fmul,
            107 => Self::Dmul,
            108 => Self::Idiv,
            109 => Self::Ldiv,
            110 => Self::Fdiv,
            111 => Self::Ddiv,
            112 => Self::Irem,
            113 => Self::Lrem,
            114 => Self::Frem,
            115 => Self::Drem,
            116 => Self::Ineg,
            117 => Self::Lneg,
            118 => Self::Fneg,
            119 => Self::Dneg,
            120 => Self::Ishl,
            121 => Self::Lshl,
            122 => Self::Ishr,
            123 => Self::Lshr,
            124 => Self::Iushr,
            125 => Self::Lushr,
            126 => Self::Iand,
            127 => Self::Land,
            128 => Self::Ior,
            129 => Self::Lor,
            130 => Self::Ixor,
            131 => Self::Lxor,
            132 => Self::Iinc(bytes.read_u8()?, bytes.read_i8()?),
            133 => Self::I2l,
            134 => Self::I2f,
            135 => Self::I2d,
            136 => Self::L2i,
            137 => Self::L2f,
            138 => Self::L2d,
            139 => Self::F2i,
            140 => Self::F2l,
            141 => Self::F2d,
            142 => Self::D2i,
            143 => Self::D2l,
            144 => Self::D2f,
            145 => Self::I2b,
            146 => Self::I2c,
            147 => Self::I2s,
            148 => Self::Lcmp,
            149 => Self::Fcmpl,
            150 => Self::Fcmpg,
            151 => Self::Dcmpl,
            152 => Self::Dcmpg,
            153 => Self::Ifeq(bytes.read_i16()?),
            154 => Self::Ifne(bytes.read_i16()?),
            155 => Self::Iflt(bytes.read_i16()?),
            156 => Self::Ifge(bytes.read_i16()?),
            157 => Self::Ifgt(bytes.read_i16()?),
            158 => Self::Ifle(bytes.read_i16()?),
            159 => Self::If_icmpeq(bytes.read_i16()?),
            160 => Self::If_icmpne(bytes.read_i16()?),
            161 => Self::If_icmplt(bytes.read_i16()?),
            162 => Self::If_icmpge(bytes.read_i16()?),
            163 => Self::If_icmpgt(bytes.read_i16()?),
            164 => Self::If_icmple(bytes.read_i16()?),
            165 => Self::If_acmpeq(bytes.read_i16()?),
            166 => Self::If_acmpne(bytes.read_i16()?),
            167 => Self::Goto(bytes.read_i16()?),
            168 => Self::Jsr(bytes.read_i16()?),
            169 => Self::Ret(bytes.read_u8()?),
            170 => {
                let position = u32::try_from(bytes.position())?;
                let padding = (4 - (position % 4)) % 4;
                for _ in 0..padding {
                    bytes.read_u8()?;
                }
                let default = bytes.read_i32()?;
                let low = bytes.read_i32()?;
                let high = bytes.read_i32()?;
                if high < low {
                    return Err(InvalidInstruction(code));
                }
                let mut offsets = Vec::new();
                for _ in low..=high {
                    let offset = bytes.read_i32()?;
                    offsets.push(offset);
                }
                let table_switch = TableSwitch {
                    default,
                    low,
                    high,
                    offsets,
                };
                Self::Tableswitch(Box::new(table_switch))
            }
            171 => {
                let position = u32::try_from(bytes.position())?;
                let padding = (4 - (position % 4)) % 4;
                for _ in 0..padding {
                    bytes.read_u8()?;
                }
                let default = bytes.read_i32()?;
                let npairs = bytes.read_i32()?;
                if npairs < 0 {
                    return Err(InvalidInstruction(code));
                }
                let mut pairs = IndexMap::new();
                let mut previous = None;
                for _ in 0..npairs {
                    let match_ = bytes.read_i32()?;
                    if previous.is_some_and(|key| key >= match_) {
                        return Err(InvalidInstruction(code));
                    }
                    previous = Some(match_);
                    let offset = bytes.read_i32()?;
                    pairs.insert(match_, offset);
                }
                let lookup_switch = LookupSwitch { default, pairs };
                Self::Lookupswitch(Box::new(lookup_switch))
            }
            172 => Self::Ireturn,
            173 => Self::Lreturn,
            174 => Self::Freturn,
            175 => Self::Dreturn,
            176 => Self::Areturn,
            177 => Self::Return,
            178 => Self::Getstatic(bytes.read_u16()?),
            179 => Self::Putstatic(bytes.read_u16()?),
            180 => Self::Getfield(bytes.read_u16()?),
            181 => Self::Putfield(bytes.read_u16()?),
            182 => Self::Invokevirtual(bytes.read_u16()?),
            183 => Self::Invokespecial(bytes.read_u16()?),
            184 => Self::Invokestatic(bytes.read_u16()?),
            185 => {
                let constant_index = bytes.read_u16()?;
                let count = bytes.read_u8()?;
                let null = bytes.read_u8()?;
                if null != 0 {
                    return Err(InvalidInstruction(code));
                }
                Self::Invokeinterface(constant_index, count)
            }
            186 => {
                let constant_index = bytes.read_u16()?;
                let null = bytes.read_u16()?;
                if null != 0 {
                    return Err(InvalidInstruction(code));
                }
                Self::Invokedynamic(constant_index)
            }
            187 => Self::New(bytes.read_u16()?),
            188 => {
                let array_type = ArrayType::from_bytes(bytes)?;
                Self::Newarray(array_type)
            }
            189 => Self::Anewarray(bytes.read_u16()?),
            190 => Self::Arraylength,
            191 => Self::Athrow,
            192 => Self::Checkcast(bytes.read_u16()?),
            193 => Self::Instanceof(bytes.read_u16()?),
            194 => Self::Monitorenter,
            195 => Self::Monitorexit,
            196 => {
                // Wide instructions
                // Get the next byte to determine the wide instruction
                let wide_code = bytes.read_u8()?;
                match wide_code {
                    21 => Self::Iload_w(bytes.read_u16()?),
                    22 => Self::Lload_w(bytes.read_u16()?),
                    23 => Self::Fload_w(bytes.read_u16()?),
                    24 => Self::Dload_w(bytes.read_u16()?),
                    25 => Self::Aload_w(bytes.read_u16()?),
                    54 => Self::Istore_w(bytes.read_u16()?),
                    55 => Self::Lstore_w(bytes.read_u16()?),
                    56 => Self::Fstore_w(bytes.read_u16()?),
                    57 => Self::Dstore_w(bytes.read_u16()?),
                    58 => Self::Astore_w(bytes.read_u16()?),
                    132 => Self::Iinc_w(bytes.read_u16()?, bytes.read_i16()?),
                    169 => Self::Ret_w(bytes.read_u16()?),
                    _ => return Err(InvalidWideInstruction(wide_code)),
                }
            }
            197 => Self::Multianewarray(bytes.read_u16()?, bytes.read_u8()?),
            198 => Self::Ifnull(bytes.read_i16()?),
            199 => Self::Ifnonnull(bytes.read_i16()?),
            200 => Self::Goto_w(bytes.read_i32()?),
            201 => Self::Jsr_w(bytes.read_i32()?),
            202 => Self::Breakpoint,
            254 => Self::Impdep1,
            255 => Self::Impdep2,
            _ => return Err(InvalidInstruction(code)),
        };
        Ok(instruction)
    }

    /// Check variable-length operands without allocating an encoded code array.
    pub(crate) fn validate_encoding(&self) -> Result<()> {
        match self {
            Self::Wide => return Err(InvalidInstruction(self.code())),
            Self::Tableswitch(table_switch) => {
                if i64::from(table_switch.high) - i64::from(table_switch.low) + 1
                    != i64::try_from(table_switch.offsets.len())?
                    || table_switch.high < table_switch.low
                {
                    return Err(InvalidInstruction(170));
                }
            }
            Self::Lookupswitch(lookup_switch) => {
                if lookup_switch
                    .pairs
                    .keys()
                    .zip(lookup_switch.pairs.keys().skip(1))
                    .any(|(a, b)| a >= b)
                {
                    return Err(InvalidInstruction(171));
                }
                i32::try_from(lookup_switch.pairs.len())?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Serialize the `Instruction` to bytes.
    ///
    /// # Errors
    ///
    /// If an instruction cannot be serialized to bytes.
    #[expect(clippy::too_many_lines)]
    #[expect(clippy::match_same_arms)]
    pub fn to_bytes(&self, bytes: &mut Cursor<Vec<u8>>) -> Result<()> {
        self.validate_encoding()?;
        bytes.write_u8(self.code())?;

        match self {
            Self::Bipush(value) => bytes.write_i8(*value)?,
            Self::Sipush(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ldc(value) => bytes.write_u8(*value)?,
            Self::Ldc_w(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Ldc2_w(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Iload(value) => bytes.write_u8(*value)?,
            Self::Lload(value) => bytes.write_u8(*value)?,
            Self::Fload(value) => bytes.write_u8(*value)?,
            Self::Dload(value) => bytes.write_u8(*value)?,
            Self::Aload(value) => bytes.write_u8(*value)?,
            Self::Istore(value) => bytes.write_u8(*value)?,
            Self::Lstore(value) => bytes.write_u8(*value)?,
            Self::Fstore(value) => bytes.write_u8(*value)?,
            Self::Dstore(value) => bytes.write_u8(*value)?,
            Self::Astore(value) => bytes.write_u8(*value)?,
            Self::Iinc(value1, value2) => {
                bytes.write_u8(*value1)?;
                bytes.write_i8(*value2)?;
            }
            Self::Ifeq(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ifne(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Iflt(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ifge(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ifgt(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ifle(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_icmpeq(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_icmpne(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_icmplt(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_icmpge(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_icmpgt(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_icmple(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_acmpeq(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::If_acmpne(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Goto(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Jsr(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ret(value) => bytes.write_u8(*value)?,
            Self::Tableswitch(table_switch) => {
                let position = i32::try_from(bytes.position())?;
                let padding = (4 - (position % 4)) % 4;
                for _ in 0..padding {
                    bytes.write_u8(0)?;
                }
                bytes.write_i32::<BigEndian>(table_switch.default)?;
                bytes.write_i32::<BigEndian>(table_switch.low)?;
                bytes.write_i32::<BigEndian>(table_switch.high)?;
                for offset in &table_switch.offsets {
                    bytes.write_i32::<BigEndian>(*offset)?;
                }
            }
            Self::Lookupswitch(lookup_switch) => {
                let position = i32::try_from(bytes.position())?;
                let padding = (4 - (position % 4)) % 4;
                for _ in 0..padding {
                    bytes.write_u8(0)?;
                }
                bytes.write_i32::<BigEndian>(lookup_switch.default)?;
                let pairs_count = i32::try_from(lookup_switch.pairs.len())?;
                bytes.write_i32::<BigEndian>(pairs_count)?;
                for (match_, offset) in &lookup_switch.pairs {
                    bytes.write_i32::<BigEndian>(*match_)?;
                    bytes.write_i32::<BigEndian>(*offset)?;
                }
            }
            Self::Getstatic(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Putstatic(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Getfield(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Putfield(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Invokevirtual(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Invokespecial(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Invokestatic(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Invokeinterface(value1, value2) => {
                bytes.write_u16::<BigEndian>(*value1)?;
                bytes.write_u8(*value2)?;
                bytes.write_u8(0)?;
            }
            Self::Invokedynamic(value) => {
                bytes.write_u16::<BigEndian>(*value)?;
                bytes.write_u16::<BigEndian>(0)?;
            }
            Self::New(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Newarray(array_type) => array_type.to_bytes(bytes)?,
            Self::Anewarray(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Checkcast(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Instanceof(value) => bytes.write_u16::<BigEndian>(*value)?,
            Self::Multianewarray(value1, value2) => {
                bytes.write_u16::<BigEndian>(*value1)?;
                bytes.write_u8(*value2)?;
            }
            Self::Ifnull(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Ifnonnull(value) => bytes.write_i16::<BigEndian>(*value)?,
            Self::Goto_w(value) => bytes.write_i32::<BigEndian>(*value)?,
            Self::Jsr_w(value) => bytes.write_i32::<BigEndian>(*value)?,
            // Wide instructions
            Self::Iload_w(value) => {
                bytes.write_u8(21)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Lload_w(value) => {
                bytes.write_u8(22)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Fload_w(value) => {
                bytes.write_u8(23)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Dload_w(value) => {
                bytes.write_u8(24)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Aload_w(value) => {
                bytes.write_u8(25)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Istore_w(value) => {
                bytes.write_u8(54)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Lstore_w(value) => {
                bytes.write_u8(55)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Fstore_w(value) => {
                bytes.write_u8(56)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Dstore_w(value) => {
                bytes.write_u8(57)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Astore_w(value) => {
                bytes.write_u8(58)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            Self::Iinc_w(value1, value2) => {
                bytes.write_u8(132)?;
                bytes.write_u16::<BigEndian>(*value1)?;
                bytes.write_i16::<BigEndian>(*value2)?;
            }
            Self::Ret_w(value) => {
                bytes.write_u8(169)?;
                bytes.write_u16::<BigEndian>(*value)?;
            }
            _ => {}
        }
        Ok(())
    }
}
