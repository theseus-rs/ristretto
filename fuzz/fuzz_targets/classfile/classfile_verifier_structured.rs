#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use arbitrary::Arbitrary;
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::verifiers::bytecode::{verify_class, VerifierConfig};
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::verifiers::error::Result as VerifyResult;
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, JavaStr, JavaString, Method, MethodAccessFlags,
    Version,
};

struct StructuredContext;

impl VerificationContext for StructuredContext {
    fn verify_member_access(&self, _access: &MemberAccess<'_>) -> VerifyResult<()> {
        Ok(())
    }

    fn is_subclass(&self, subclass: &JavaStr, superclass: &JavaStr) -> VerifyResult<bool> {
        self.is_assignable(superclass, subclass)
    }

    fn is_assignable(&self, target: &JavaStr, source: &JavaStr) -> VerifyResult<bool> {
        Ok(target == source || target == "java/lang/Object")
    }

    fn common_superclass(&self, class1: &JavaStr, class2: &JavaStr) -> VerifyResult<JavaString> {
        if class1 == class2 {
            Ok(class1.to_owned())
        } else {
            Ok(JavaString::from("java/lang/Object"))
        }
    }
}

#[derive(Arbitrary, Debug)]
enum OpChoice {
    Nop,
    AconstNull,
    Iconst(i8),
    Iload(u8),
    Istore(u8),
    Aload(u8),
    Astore(u8),
    Iadd,
    Isub,
    Pop,
    Dup,
    Swap,
    Ireturn,
    Return,
    Goto(u8),
    Ifeq(u8),
    Athrow,
}

#[derive(Arbitrary, Debug)]
struct StructuredClass {
    version_idx: u8,
    max_stack: u8,
    max_locals: u8,
    ops: Vec<OpChoice>,
    handlers: Vec<(u8, u8, u8)>,
    byte_mutations: Vec<(u16, u8)>,
}

fuzz_target!(|input: StructuredClass| {
    let mut cp = ConstantPool::default();
    let Ok(this_class) = cp.add_class("FuzzVerify") else {
        return;
    };
    let Ok(super_class) = cp.add_class("java/lang/Object") else {
        return;
    };
    let Ok(code_idx) = cp.add_utf8("Code") else {
        return;
    };
    let Ok(name_idx) = cp.add_utf8("m") else {
        return;
    };
    let Ok(desc_idx) = cp.add_utf8("(I)I") else {
        return;
    };

    let op_count = input.ops.len().min(32).max(1) as u16;
    let mut code = Vec::with_capacity(op_count as usize);
    for op in input.ops.iter().take(32) {
        let inst = match *op {
            OpChoice::Nop => Instruction::Nop,
            OpChoice::AconstNull => Instruction::Aconst_null,
            OpChoice::Iconst(v) => Instruction::Bipush(v),
            OpChoice::Iload(idx) => Instruction::Iload(idx % 8),
            OpChoice::Istore(idx) => Instruction::Istore(idx % 8),
            OpChoice::Aload(idx) => Instruction::Aload(idx % 8),
            OpChoice::Astore(idx) => Instruction::Astore(idx % 8),
            OpChoice::Iadd => Instruction::Iadd,
            OpChoice::Isub => Instruction::Isub,
            OpChoice::Pop => Instruction::Pop,
            OpChoice::Dup => Instruction::Dup,
            OpChoice::Swap => Instruction::Swap,
            OpChoice::Ireturn => Instruction::Ireturn,
            OpChoice::Return => Instruction::Return,
            OpChoice::Goto(target) => {
                Instruction::Goto(i16::try_from(u16::from(target) % op_count).unwrap_or(0))
            }
            OpChoice::Ifeq(target) => {
                Instruction::Ifeq(i16::try_from(u16::from(target) % op_count).unwrap_or(0))
            }
            OpChoice::Athrow => Instruction::Athrow,
        };
        code.push(inst);
    }
    if code.is_empty() {
        code.push(Instruction::Iconst_0);
        code.push(Instruction::Ireturn);
    }

    let exception_table: Vec<ExceptionTableEntry> = input
        .handlers
        .iter()
        .take(4)
        .map(|&(s, e, h)| ExceptionTableEntry {
            range_pc: u16::from(s) % op_count..u16::from(e) % op_count,
            handler_pc: u16::from(h) % op_count,
            catch_type: 0,
        })
        .collect();

    let version = match input.version_idx % 5 {
        0 => Version::Java8 { minor: 0 },
        1 => Version::Java11 { minor: 0 },
        2 => Version::Java17 { minor: 0 },
        3 => Version::Java21 { minor: 0 },
        _ => Version::Java25 { minor: 0 },
    };

    let cf = ClassFile {
        version,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        super_class,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: u16::from(input.max_stack % 16),
                max_locals: u16::from(input.max_locals % 16),
                code,
                exception_table,
                attributes: Vec::new(),
            }],
        }],
        ..Default::default()
    };

    let _ = cf.verify();
    let _ = verify_class(&cf, &StructuredContext, &VerifierConfig::default());

    let mut bytes = Vec::new();
    if cf.to_bytes(&mut bytes).is_ok() {
        for &(pos, val) in input.byte_mutations.iter().take(8) {
            if !bytes.is_empty() {
                let idx = usize::from(pos) % bytes.len();
                bytes[idx] ^= val;
            }
        }
        if let Ok(parsed) = ClassFile::from_slice(&bytes) {
            let _ = parsed.verify();
            let _ = verify_class(&parsed, &StructuredContext, &VerifierConfig::default());
        }
    }
});
