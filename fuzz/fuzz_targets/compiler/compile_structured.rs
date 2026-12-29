#![no_main]
#[macro_use]
extern crate libfuzzer_sys;

use arbitrary::Arbitrary;
use ristretto_classfile::ClassFile;
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion,
};
use std::sync::{Arc, OnceLock};

#[derive(Arbitrary, Debug)]
enum FuzzType {
    Int,
    Long,
    Double,
    Boolean,
    StringTy,
    ObjectTy,
    IntArray,
}

impl FuzzType {
    const fn as_java(&self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Long => "long",
            Self::Double => "double",
            Self::Boolean => "boolean",
            Self::StringTy => "String",
            Self::ObjectTy => "Object",
            Self::IntArray => "int[]",
        }
    }
}

#[derive(Arbitrary, Debug)]
enum FuzzExpr {
    IntLit(i16),
    BoolLit(bool),
    NullLit,
    StrLit(u8),
    Var(u8),
    BinAdd(u8, u8),
    Ternary(bool, i8, i8),
}

impl FuzzExpr {
    fn emit(&self, out: &mut String) {
        use std::fmt::Write;
        match self {
            Self::IntLit(v) => {
                let _ = write!(out, "{v}");
            }
            Self::BoolLit(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::NullLit => out.push_str("null"),
            Self::StrLit(n) => {
                let _ = write!(out, "\"s{n}\"");
            }
            Self::Var(i) => {
                let _ = write!(out, "v{}", i % 4);
            }
            Self::BinAdd(a, b) => {
                let _ = write!(out, "(v{} + v{})", a % 4, b % 4);
            }
            Self::Ternary(c, a, b) => {
                let _ = write!(out, "({c} ? {a} : {b})");
            }
        }
    }
}

#[derive(Arbitrary, Debug)]
struct FuzzProgram {
    fields: Vec<(FuzzType, FuzzExpr)>,
    return_type: FuzzType,
    stmts: Vec<(FuzzType, FuzzExpr)>,
    ret_expr: FuzzExpr,
}

fn empty_cp() -> Arc<ClassPathIndex> {
    static CP: OnceLock<Arc<ClassPathIndex>> = OnceLock::new();
    Arc::clone(CP.get_or_init(|| Arc::new(ClassPathIndex::empty())))
}

fuzz_target!(|prog: FuzzProgram| {
    use std::fmt::Write;
    let mut src = String::from("class FuzzGen {\n");
    for (i, (ty, init)) in prog.fields.iter().take(4).enumerate() {
        let _ = write!(src, "    {} f{i} = ", ty.as_java());
        init.emit(&mut src);
        src.push_str(";\n");
    }
    let _ = writeln!(
        src,
        "    {} run(int v0, long v1, boolean v2, Object v3) {{",
        prog.return_type.as_java()
    );
    for (i, (ty, expr)) in prog.stmts.iter().take(6).enumerate() {
        let _ = write!(src, "        {} l{i} = ", ty.as_java());
        expr.emit(&mut src);
        src.push_str(";\n");
    }
    src.push_str("        return ");
    prog.ret_expr.emit(&mut src);
    src.push_str(";\n    }\n}\n");

    let compiler = Compiler::with_classpath(
        CompilerOptions {
            source_version: SourceVersion::Java25,
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            use_default_class_path: false,
            ..CompilerOptions::default()
        },
        empty_cp(),
    );
    if let Ok(output) = compiler.compile_sources(&[SourceUnit::new("FuzzGen.java", src.as_str())]) {
        for bytes in output.classes.values() {
            if let Ok(cf) = ClassFile::from_bytes(bytes.as_slice()) {
                let _ = cf.verify();
            }
        }
    }
});
