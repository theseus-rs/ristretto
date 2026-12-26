//! Comprehensive unit & API coverage tests for `ristretto_compiler` core modules:
//! tokens, versions, VFS, spans, interner, errors, CLI options, constant evaluation,
//! type model/hierarchy/inference, driver fast-exit & annotation processor hosts,
//! classpath archives (JAR/JMOD/dir/ct.sym/rt.jar), and LSP `Workspace`/`Analysis`.

use crate::harness::{make_compiler, openjdk_25_home, shared_classpath};
use ahash::AHashMap;
use ristretto_compiler::ast::{CompilationUnit, PrimitiveKind};
use ristretto_compiler::lexer::TokenKind;
use ristretto_compiler::sema::const_eval::{
    ConstValue, parse_float_or_double, parse_int_literal, parse_long_literal,
};
use ristretto_compiler::types::hierarchy::{
    TypeHierarchy, binary_numeric_promotion, build_type_param_subst, is_assignable, is_castable,
    is_erased_subtype, is_primitive_widening, lub, project_supertype, unary_numeric_promotion,
};
use ristretto_compiler::types::inference::{InferenceContext, infer_diamond_type_args};
use ristretto_compiler::types::{ClassType, Type, TypeArena, TypeArg, TypeArgs, TypeId, TypeVar};
use ristretto_compiler::{
    AnnotationProcessorHost, ClassPathIndex, ColorMode, Compiler, CompilerOptions, DebugInfo,
    Error, ErrorFormat, FileId, Interner, LineCol, LineIndex, LintOptions, MemoryFileSystem,
    NativeFileSystem, OverlayFileSystem, ProcMode, SourceFile, SourceUnit, SourceVersion, Span,
    Symbol, TargetVersion, TextRange, VirtualFileSystem, Workspace,
};
use smallvec::SmallVec;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use tempfile::tempdir;
use zip::write::SimpleFileOptions;

#[test]
fn token_kind_descriptions_and_predicates() {
    let all = [
        TokenKind::Ident,
        TokenKind::IntLiteral,
        TokenKind::FloatLiteral,
        TokenKind::CharLiteral,
        TokenKind::StringLiteral,
        TokenKind::TextBlock,
        TokenKind::KwAbstract,
        TokenKind::KwAssert,
        TokenKind::KwBoolean,
        TokenKind::KwBreak,
        TokenKind::KwByte,
        TokenKind::KwCase,
        TokenKind::KwCatch,
        TokenKind::KwChar,
        TokenKind::KwClass,
        TokenKind::KwConst,
        TokenKind::KwContinue,
        TokenKind::KwDefault,
        TokenKind::KwDo,
        TokenKind::KwDouble,
        TokenKind::KwElse,
        TokenKind::KwEnum,
        TokenKind::KwExtends,
        TokenKind::KwFalse,
        TokenKind::KwFinal,
        TokenKind::KwFinally,
        TokenKind::KwFloat,
        TokenKind::KwFor,
        TokenKind::KwGoto,
        TokenKind::KwIf,
        TokenKind::KwImplements,
        TokenKind::KwImport,
        TokenKind::KwInstanceof,
        TokenKind::KwInt,
        TokenKind::KwInterface,
        TokenKind::KwLong,
        TokenKind::KwNative,
        TokenKind::KwNew,
        TokenKind::KwNull,
        TokenKind::KwPackage,
        TokenKind::KwPrivate,
        TokenKind::KwProtected,
        TokenKind::KwPublic,
        TokenKind::KwReturn,
        TokenKind::KwShort,
        TokenKind::KwStatic,
        TokenKind::KwStrictfp,
        TokenKind::KwSuper,
        TokenKind::KwSwitch,
        TokenKind::KwSynchronized,
        TokenKind::KwThis,
        TokenKind::KwThrow,
        TokenKind::KwThrows,
        TokenKind::KwTransient,
        TokenKind::KwTrue,
        TokenKind::KwTry,
        TokenKind::KwVoid,
        TokenKind::KwVolatile,
        TokenKind::KwWhile,
        TokenKind::KwUnderscore,
        TokenKind::LParen,
        TokenKind::RParen,
        TokenKind::LBrace,
        TokenKind::RBrace,
        TokenKind::LBracket,
        TokenKind::RBracket,
        TokenKind::Semi,
        TokenKind::Comma,
        TokenKind::Dot,
        TokenKind::Ellipsis,
        TokenKind::At,
        TokenKind::ColonColon,
        TokenKind::Eq,
        TokenKind::Gt,
        TokenKind::Lt,
        TokenKind::Bang,
        TokenKind::Tilde,
        TokenKind::Question,
        TokenKind::Colon,
        TokenKind::Arrow,
        TokenKind::EqEq,
        TokenKind::GtEq,
        TokenKind::LtEq,
        TokenKind::BangEq,
        TokenKind::AmpAmp,
        TokenKind::PipePipe,
        TokenKind::PlusPlus,
        TokenKind::MinusMinus,
        TokenKind::Plus,
        TokenKind::Minus,
        TokenKind::Star,
        TokenKind::Slash,
        TokenKind::Amp,
        TokenKind::Pipe,
        TokenKind::Caret,
        TokenKind::Percent,
        TokenKind::LtLt,
        TokenKind::GtGt,
        TokenKind::GtGtGt,
        TokenKind::PlusEq,
        TokenKind::MinusEq,
        TokenKind::StarEq,
        TokenKind::SlashEq,
        TokenKind::AmpEq,
        TokenKind::PipeEq,
        TokenKind::CaretEq,
        TokenKind::PercentEq,
        TokenKind::LtLtEq,
        TokenKind::GtGtEq,
        TokenKind::GtGtGtEq,
        TokenKind::Invalid,
        TokenKind::Eof,
    ];
    let mut kw_count = 0usize;
    let mut prim_count = 0usize;
    let mut assign_count = 0usize;
    for kind in all {
        assert_ne!(kind.description(), "");
        if kind.is_keyword() {
            kw_count += 1;
        }
        if kind.is_primitive_type() {
            prim_count += 1;
        }
        if kind.is_assignment_op() {
            assign_count += 1;
        }
    }
    assert_eq!(kw_count, 54);
    assert_eq!(prim_count, 8);
    assert_eq!(assign_count, 12);
}

#[test]
fn versions_all_source_and_target_roundtrips() {
    for major in 0u16..=25 {
        let sv = SourceVersion::from_major(major).expect("valid major");
        assert_eq!(sv.feature(), major);
        let displayed = sv.to_string();
        assert_eq!(SourceVersion::from_str(&displayed), Ok(sv));
        let tv = sv.default_target();
        assert_eq!(tv.feature(), major);
        assert_eq!(tv.to_string(), displayed);
        assert_eq!(TargetVersion::from_str(&displayed), Ok(tv));
        let _ = tv.class_file_version();
        assert_eq!(sv.ct_sym_code().is_some(), major >= 8);
        assert_eq!(sv.has_strictfp_keyword(), major >= 2);
        assert_eq!(sv.supports_assert(), major >= 4);
        assert_eq!(sv.supports_generics(), major >= 5);
        assert_eq!(sv.has_enum_keyword(), major >= 5);
        assert_eq!(sv.supports_java7_features(), major >= 7);
        assert_eq!(sv.supports_lambdas(), major >= 8);
        assert_eq!(sv.supports_modules(), major >= 9);
        assert_eq!(sv.is_underscore_keyword(), major >= 9);
        assert_eq!(sv.supports_var(), major >= 10);
        assert_eq!(sv.supports_lambda_var(), major >= 11);
        assert_eq!(sv.supports_switch_expressions(), major >= 14);
        assert_eq!(sv.supports_text_blocks(), major >= 15);
        assert_eq!(sv.supports_records(), major >= 16);
        assert_eq!(sv.supports_sealed_classes(), major >= 17);
        assert_eq!(sv.supports_pattern_switch(), major >= 21);
        assert_eq!(sv.supports_unnamed_variables(), major >= 22);
        assert_eq!(sv.supports_module_imports(), major >= 25);
        assert_eq!(sv.supports_compact_source_files(), major >= 25);
        assert_eq!(sv.supports_flexible_constructors(), major >= 25);
        assert_eq!(tv.supports_ldc_class(), major >= 5);
        assert_eq!(tv.requires_stack_map_table(), major >= 6);
        assert_eq!(tv.supports_invokedynamic(), major >= 7);
        assert_eq!(tv.uses_indy_string_concat(), major >= 9);
        assert_eq!(tv.uses_nestmates(), major >= 11);
        assert_eq!(tv.supports_switch_bootstraps(), major >= 21);
    }
    assert_eq!(SourceVersion::from_major(26), None);
    for legacy in ["1.5", "1.6", "1.7", "1.8", "1.9", "1.10"] {
        assert!(SourceVersion::from_str(legacy).is_ok());
    }
    assert!(SourceVersion::from_str("bogus").is_err());
}

#[test]
fn vfs_native_memory_and_overlay_operations() {
    let dir = tempdir().expect("tempdir");
    let file_a = dir.path().join("A.java");
    let file_b = dir.path().join("B.java");
    std::fs::write(&file_a, "class A {}").expect("write A");
    std::fs::write(&file_b, "class B {}").expect("write B");

    let native = NativeFileSystem;
    assert!(native.is_dir(dir.path()));
    assert!(native.is_file(&file_a));
    assert_eq!(native.read_to_string(&file_a).expect("read"), "class A {}");
    let native_entries = native.read_dir(dir.path()).expect("read_dir");
    assert_eq!(native_entries.len(), 2);

    let mem = MemoryFileSystem::new();
    mem.set_text("A.java", "class A2 {}");
    mem.set_text("pkg/C.java", "class C {}");
    mem.set_bytes("bin/data.bin", vec![0xFF, 0xFE]);
    assert!(mem.is_dir(Path::new("")));
    assert!(mem.is_dir(Path::new("pkg")));
    assert_eq!(mem.paths().len(), 3);
    assert!(mem.read_bytes(Path::new("missing.java")).is_err());
    assert!(mem.read_to_string(Path::new("bin/data.bin")).is_err());
    let root_children = mem.read_dir(Path::new("")).expect("root read_dir");
    assert!(root_children.contains(&PathBuf::from("A.java")));
    assert!(root_children.contains(&PathBuf::from("pkg")));
    assert!(mem.remove("bin/data.bin"));
    assert!(!mem.remove("bin/data.bin"));

    let overlay_layer = MemoryFileSystem::new();
    overlay_layer.set_text(&file_a, "class AOverlay {}");
    let overlay = OverlayFileSystem::new(overlay_layer, Arc::new(NativeFileSystem));
    overlay
        .overlay()
        .set_text(dir.path().join("D.java"), "class D {}");
    assert!(overlay.is_file(&file_a));
    assert!(overlay.is_file(&file_b));
    assert!(overlay.is_dir(dir.path()));
    assert_eq!(
        overlay.read_to_string(&file_a).expect("overlay hit"),
        "class AOverlay {}"
    );
    assert_eq!(
        overlay.read_to_string(&file_b).expect("base fallback"),
        "class B {}"
    );
    let merged = overlay.read_dir(dir.path()).expect("merged read_dir");
    assert!(merged.len() >= 3);
}

#[test]
fn span_interner_and_error_edge_cases() {
    let empty = TextRange::empty(4);
    assert!(empty.is_empty());
    assert!(empty.contains(4));
    assert!(!empty.contains(5));
    assert!(TextRange::new(5, 3).is_empty());

    let s1 = Span::offsets(FileId(0), 1, 3);
    let s2 = Span::offsets(FileId(1), 4, 6);
    assert_eq!(s1.merge(s2), s1);

    // Standalone CR line endings & multi-byte UTF-8 boundary fallback
    let cr_text = "alpha\rbeta\r\ngamma\rδ";
    let idx = LineIndex::new(cr_text);
    assert_eq!(idx.line_count(), 4);
    assert_eq!(idx.line_text(cr_text, 1), "alpha");
    assert_eq!(idx.line_text(cr_text, 2), "beta");
    assert_eq!(idx.line_text(cr_text, 3), "gamma");
    assert_eq!(idx.line_text(cr_text, 99), "");
    assert_eq!(idx.line_range(cr_text, 2), Some(TextRange::new(6, 10)));
    assert_eq!(idx.line_range(cr_text, 99), None);
    let delta_byte = u32::try_from(cr_text.len() - 1).expect("u32");
    let lc = idx.line_col(cr_text, delta_byte);
    assert_eq!(lc.line, 4);
    assert_eq!(
        idx.offset(cr_text, LineCol::new(99, 1)) as usize,
        cr_text.len()
    );
    let sf = SourceFile::new(FileId(0), "Cr.java", cr_text);
    assert_eq!(sf.line_index().line_number(0), 1);

    // Interner & Symbol traits
    assert_eq!(Symbol::lookup(""), Some(Symbol::EMPTY));
    let sym = Symbol::intern("cov_unique_sym_alpha");
    let as_str: &str = sym.as_ref();
    assert_eq!(as_str, "cov_unique_sym_alpha");
    assert_eq!(format!("{sym:?}"), "\"cov_unique_sym_alpha\"");
    let sym_owned = String::from("cov_unique_sym_alpha");
    assert_eq!(sym, *"cov_unique_sym_alpha");
    assert_eq!(*"cov_unique_sym_alpha", sym);
    assert_eq!(sym, "cov_unique_sym_alpha");
    assert_eq!("cov_unique_sym_alpha", sym);
    assert_eq!(sym, sym_owned);
    assert_eq!(sym_owned, sym);
    let interner = Interner::default();
    assert!(interner.is_empty());
    let s_a = interner.intern("foo");
    let s_b = interner.intern("foo");
    assert_eq!(s_a, s_b);
    assert_eq!(&*interner.resolve(s_a), "foo");
    assert_eq!(&*interner.resolve(Symbol(999_999)), "");
    assert!(interner.len() >= 2);
    assert!(format!("{interner:?}").contains("Interner"));

    let io_err = Error::from(std::io::Error::other("disk full"));
    assert!(io_err.to_string().contains("disk full"));
}

#[test]
fn options_all_flags_argfiles_and_errors() {
    let dir = tempdir().expect("tempdir");
    let argfile = dir.path().join("args.txt");
    std::fs::write(
        &argfile,
        "# header comment\n-sourcepath 'src/a'\n-Xlint:all,serial,-rawtypes\n\"With\\n\\r\\t\\\\Quote.java\"\n",
    )
    .expect("write argfile");

    let fake_jdk = dir.path().join("fake_jdk");
    std::fs::create_dir_all(fake_jdk.join("lib")).expect("create fake jdk lib");
    std::fs::write(fake_jdk.join("lib/modules"), []).expect("write fake modules");
    let fake_jdk_str = fake_jdk.to_string_lossy().into_owned();

    let at_arg = format!("@{}", argfile.display());
    let opts = CompilerOptions::parse_javac_args(&[
        "-s",
        "gen-src",
        "-h",
        "gen-hdr",
        "-cp",
        "a.jar",
        "--class-path=b.jar",
        "--source-path=src/b",
        "-p",
        "mods1",
        "--module-path=mods2",
        "--module-source-path",
        "msrc",
        "--patch-module",
        "java.base=patch1",
        "--patch-module=java.sql=patch2",
        "--add-exports",
        "java.base/jdk.internal.misc=ALL-UNNAMED",
        "--add-exports=java.base/sun.nio.ch=app.mod",
        "--add-modules",
        "java.sql,java.xml",
        "--limit-modules",
        "java.base",
        "--system",
        "none",
        "--system",
        &fake_jdk_str,
        "-bootclasspath",
        "rt.jar",
        "-encoding",
        "UTF-8",
        "-g:none",
        "-g:lines,vars,source",
        "-g:none",
        "-g:lines",
        "-deprecation",
        "-nowarn",
        "-Werror",
        "-verbose",
        "-Xlint",
        "-Xlint:none",
        "-Xlint:all,-cast,unchecked",
        "-processor",
        "com.example.ProcA,com.example.ProcB",
        "-processorpath",
        "proc.jar",
        "-proc:none",
        "-proc:only",
        "-proc:full",
        "-Akey=val",
        "-Xplugin:MyPlugin",
        "-J-Xmx512m",
        "-XDfoo",
        "-Xdoclint:none",
        "-Xstdout",
        "out.log",
        "-extdirs",
        "ext",
        "-endorseddirs",
        "endorsed",
        "-implicit:none",
        "-Xprefer:source",
        "--enable-preview",
        "-Xmaxerrs",
        "50",
        "-Xmaxwarns",
        "25",
        &at_arg,
    ])
    .expect("parse all flags");

    assert!(opts.has_file_output_options());
    assert!(opts.requires_jvm_plugins_or_processors());
    assert_eq!(opts.class_path.len(), 1);
    assert_eq!(opts.source_path.len(), 1);
    assert_eq!(opts.module_path.len(), 1);
    assert_eq!(opts.module_source_path.len(), 1);
    assert_eq!(opts.patch_modules.len(), 2);
    assert_eq!(opts.add_exports.len(), 2);
    assert_eq!(opts.add_modules, vec!["java.sql", "java.xml"]);
    assert_eq!(opts.limit_modules, vec!["java.base"]);
    assert_eq!(opts.java_home, Some(fake_jdk));
    assert_eq!(opts.boot_class_path.len(), 1);
    assert_eq!(
        opts.debug_info,
        DebugInfo {
            lines: true,
            vars: false,
            source: false,
        }
    );
    assert!(opts.deprecation && opts.nowarn && opts.warnings_as_errors && opts.verbose);
    assert_eq!(opts.proc_mode, ProcMode::Full);
    assert_eq!(opts.max_errors, 50);
    assert_eq!(opts.max_warnings, 25);
    assert_eq!(opts.source_files.len(), 1);

    let release = CompilerOptions::parse_javac_args(&["--release=21"]).expect("release");
    assert_eq!(release.release, Some(SourceVersion::Java21));

    let mut lint_none = LintOptions {
        none: true,
        all: true,
        ..LintOptions::default()
    };
    assert!(!lint_none.is_enabled("unchecked"));
    lint_none.none = false;
    assert!(lint_none.is_enabled("unchecked"));

    let mut proc_none_opts = CompilerOptions::default();
    proc_none_opts.processors.push("P".to_string());
    proc_none_opts.proc_mode = ProcMode::None;
    assert!(!proc_none_opts.requires_jvm_plugins_or_processors());
    assert!(!proc_none_opts.has_file_output_options());

    // Error paths
    assert!(CompilerOptions::parse_javac_args(&["-g:bogus"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["-proc:bogus"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["-Xmaxerrs", "nan"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["-Xmaxwarns", "nan"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["--patch-module", "noequals"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["--patch-module", "=dir"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["--add-exports", "noequals"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["--add-exports", "noslash=ALL"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["--unknown-flag"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["-d"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["--release", "17", "-source", "17"]).is_err());
    assert!(CompilerOptions::parse_javac_args(&["-source", "17", "-target", "11"]).is_err());

    // Cyclic @argfile detection
    let cyc = dir.path().join("cyc.args");
    std::fs::write(&cyc, format!("@{}\n", cyc.display())).expect("write cyclic");
    assert!(CompilerOptions::parse_javac_args(&[format!("@{}", cyc.display())]).is_err());
}

#[test]
fn const_eval_values_casts_literals_and_java_expressions() {
    let vals = [
        ConstValue::Bool(true),
        ConstValue::Byte(5),
        ConstValue::Short(12),
        ConstValue::Char(u16::from(b'A')),
        ConstValue::Int(42),
        ConstValue::Long(100),
        ConstValue::Float(1.5),
        ConstValue::Float(2.0),
        ConstValue::Float(1e9),
        ConstValue::Float(f32::NAN),
        ConstValue::Float(f32::INFINITY),
        ConstValue::Float(f32::NEG_INFINITY),
        ConstValue::Double(2.5),
        ConstValue::Double(3.0),
        ConstValue::Double(1e12),
        ConstValue::Double(f64::NAN),
        ConstValue::Double(f64::INFINITY),
        ConstValue::Double(f64::NEG_INFINITY),
        ConstValue::String("hi".encode_utf16().collect()),
    ];
    let prims = [
        PrimitiveKind::Boolean,
        PrimitiveKind::Byte,
        PrimitiveKind::Short,
        PrimitiveKind::Char,
        PrimitiveKind::Int,
        PrimitiveKind::Long,
        PrimitiveKind::Float,
        PrimitiveKind::Double,
    ];
    for v in &vals {
        let _ = v.ty();
        let _ = v.as_i32();
        let _ = v.as_i64();
        let _ = v.as_f64();
        assert_ne!(v.to_java_string(), "");
        for p in prims {
            let _ = v.cast_to_primitive(p);
        }
    }

    assert_eq!(parse_int_literal("0x10", true), Ok(-16));
    assert_eq!(parse_int_literal("0b1010", true), Ok(-10));
    assert_eq!(parse_int_literal("077", true), Ok(-63));
    assert_eq!(parse_int_literal("2147483648", true), Ok(i32::MIN));
    assert!(parse_int_literal("2147483649", true).is_err());
    assert!(parse_int_literal("2147483648", false).is_err());
    assert!(parse_int_literal("0xFFFFFFFFF", false).is_err());

    assert_eq!(parse_long_literal("0x10L", true), Ok(-16));
    assert_eq!(parse_long_literal("0b1010L", true), Ok(-10));
    assert_eq!(parse_long_literal("077L", true), Ok(-63));
    assert_eq!(
        parse_long_literal("9223372036854775808L", true),
        Ok(i64::MIN)
    );
    assert!(parse_long_literal("9223372036854775809L", true).is_err());
    assert!(parse_long_literal("9223372036854775808L", false).is_err());
    assert!(parse_long_literal("0x1FFFFFFFFFFFFFFFFL", false).is_err());

    assert!(parse_float_or_double("0x1.fp3f", true).is_ok());
    assert!(parse_float_or_double("1e400", false).is_err());
    assert!(parse_float_or_double("1e50f", true).is_err());
    assert!(parse_float_or_double("0xbad", false).is_err());

    // Compile-time constant folding over every unary/binary/shift/relational/logical/ternary/cast op
    let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let src = r#"
public class ConstFold {
    static final int I1 = +10;
    static final int I2 = -10;
    static final int I3 = ~10;
    static final int I4 = 10 + 3 - 2 * 4 / 2 % 3;
    static final int I5 = (1 << 4) | (64 >> 2) ^ ( -8 >>> 1 ) & 0xFF;
    static final long L1 = +10L - -3L + ~1L + (100L * 2L / 3L % 7L);
    static final long L2 = (1L << 5) | (64L >> 2) ^ (-8L >>> 1) & 0xFFL;
    static final float F1 = +1.5f + -0.5f - 0.25f * 2.0f / 2.0f % 1.0f;
    static final double D1 = +2.5 + -0.5 - 0.5 * 3.0 / 2.0 % 1.0;
    static final boolean B1 = !false && (true || false) & (true | false) ^ (true == false) ^ (true != false);
    static final boolean B2 = (1 < 2) && (2 <= 2) && (3 > 2) && (3 >= 3) && (1 == 1) && (1 != 2);
    static final boolean B3 = (1L < 2L) && (2L <= 2L) && (3L > 2L) && (3L >= 3L) && (1L == 1L) && (1L != 2L);
    static final boolean B4 = (1.0f < 2.0f) && (2.0f <= 2.0f) && (3.0f > 2.0f) && (3.0f >= 3.0f) && (1.0f == 1.0f) && (1.0f != 2.0f);
    static final boolean B5 = (1.0 < 2.0) && (2.0 <= 2.0) && (3.0 > 2.0) && (3.0 >= 3.0) && (1.0 == 1.0) && (1.0 != 2.0);
    static final boolean B6 = ("a" == "a") && ("a" != "b");
    static final int T1 = B1 ? 10 : 20;
    static final int T2 = !B1 ? 10 : 20;
    static final byte CAST_B = (byte) 300;
    static final short CAST_S = (short) 40000;
    static final char CAST_C = (char) 65;
    static final int UNARY_BSC = +CAST_B + -CAST_B + ~CAST_B + +CAST_S + -CAST_S + ~CAST_S + +CAST_C + -CAST_C + ~CAST_C;
    static final String CAST_STR = (java.lang.String) "qualified";
    static final long CAST_L = (long) 42.5;
    static final float CAST_F = (float) 3.5;
    static final double CAST_D = (double) 10L;
    static final String S1 = "v=" + I4 + L1 + F1 + D1 + B1 + CAST_C + CAST_B + CAST_S + UNARY_BSC + CAST_STR;
}
"#;
    let out = compiler
        .compile_sources(&[SourceUnit::new("ConstFold.java", src)])
        .expect("const fold compiles");
    assert!(out.is_ok());
    assert_eq!(out.into_emitted().len(), 1);
}

#[derive(Default)]
struct MiniHierarchy {
    supers: AHashMap<Symbol, Symbol>,
    ifaces: AHashMap<Symbol, SmallVec<Symbol, 4>>,
    type_params: AHashMap<Symbol, SmallVec<Symbol, 4>>,
    interfaces: ahash::AHashSet<Symbol>,
    finals: ahash::AHashSet<Symbol>,
}

impl TypeHierarchy for MiniHierarchy {
    fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
        self.supers.get(&internal_name).copied()
    }
    fn interface_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        self.ifaces.get(&internal_name).cloned().unwrap_or_default()
    }
    fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        self.type_params
            .get(&internal_name)
            .cloned()
            .unwrap_or_default()
    }
    fn is_interface(&self, internal_name: Symbol) -> bool {
        self.interfaces.contains(&internal_name)
    }
    fn is_final(&self, internal_name: Symbol) -> bool {
        self.finals.contains(&internal_name)
    }
}

#[test]
fn type_model_hierarchy_and_inference_coverage() {
    let mut arena = TypeArena::default();
    assert!(arena.is_empty());
    let custom = arena.intern(Type::class("com/example/Foo"));
    assert_eq!(arena.get(custom), &Type::class("com/example/Foo"));
    assert!(!arena.is_empty());
    assert!(arena.len() > 13);
    assert_eq!(arena.get(TypeId(99_999)), &Type::Error);

    let mut targs = TypeArgs::from_vec(vec![TypeArg::unbounded()]);
    targs.clear();
    assert!(targs.is_empty());

    let tv_t = TypeVar {
        name: Symbol::intern("T"),
        owner: Symbol::intern("Outer"),
        upper_bound: Arc::new(Type::object()),
        lower_bound: None,
        capture_id: 0,
    };
    let tv_u = TypeVar {
        name: Symbol::intern("U"),
        owner: Symbol::intern("Inner"),
        upper_bound: Arc::new(Type::TypeVar(tv_t.clone())),
        lower_bound: None,
        capture_id: 0,
    };
    let mut tv_set = ahash::AHashSet::new();
    tv_set.insert(tv_t.clone());
    assert!(tv_set.contains(&tv_t));

    let outer_ct = ClassType::parameterized(
        "com/Outer",
        vec![TypeArg::Exact(Type::TypeVar(tv_t.clone()))],
    );
    let inner_ct = ClassType::parameterized(
        "com/Outer$Inner",
        vec![
            TypeArg::Wildcard {
                upper: Some(Arc::new(Type::TypeVar(tv_u.clone()))),
                lower: None,
            },
            TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(Type::string())),
            },
        ],
    )
    .with_owner(outer_ct);
    assert!(inner_ct.contains_type_var());
    assert_eq!(inner_ct, inner_ct.clone());
    assert_ne!(inner_ct, ClassType::raw("com/Outer$Inner"));

    let mut sub_map = AHashMap::new();
    sub_map.insert(Symbol::intern("T"), Type::string());
    sub_map.insert(Symbol::intern("U"), Type::class("java/lang/Integer"));
    let inner_sub = inner_ct.substitute(&sub_map);
    let inner_ty = Type::Class(inner_sub);
    assert!(inner_ty.needs_generic_signature());
    assert!(inner_ty.generic_signature().contains(".Inner<"));

    let intersection_ty = Type::Intersection(Arc::from(vec![
        Type::class("java/lang/Number"),
        Type::class("java/lang/Comparable"),
    ]));
    assert_eq!(intersection_ty.clone(), intersection_ty);
    assert_eq!(intersection_ty.internal_name(), "java/lang/Number");
    assert_eq!(intersection_ty.generic_signature(), "Ljava/lang/Number;");
    let _ = intersection_ty.needs_generic_signature();
    let _ = intersection_ty.substitute(&sub_map);
    let _ = intersection_ty.tag_type_vars(&[Symbol::intern("T")], Symbol::METHOD_TYPE_VAR_TAG);
    let _ = Type::Class(inner_ct.clone())
        .tag_type_vars(&[Symbol::intern("T")], Symbol::METHOD_TYPE_VAR_TAG);
    let _ = Type::Class(inner_ct.clone()).substitute_for_owner(&sub_map, Symbol::intern("Outer"));

    assert!(Type::Primitive(PrimitiveKind::Float).is_floating());
    assert!(Type::Primitive(PrimitiveKind::Double).is_floating());
    assert!(!Type::Primitive(PrimitiveKind::Int).is_floating());
    assert_eq!(Type::class_raw().internal_name(), "java/lang/Class");
    assert!(Type::class_of(&Type::string()).needs_generic_signature());
    assert_eq!(
        Type::runtime_exception().internal_name(),
        "java/lang/RuntimeException"
    );
    assert_eq!(Type::java_error().internal_name(), "java/lang/Error");
    assert_eq!(Type::Void.internal_name(), "java/lang/Object");
    assert_eq!(Type::from_descriptor("???"), Type::Error);
    // Multi-segment inner class generic signature, unboxed_primitive, and Display for all Type variants
    let sig_nested = ristretto_compiler::classpath::signature::parse_field_signature(
        "Lpkg/Outer<Ljava/lang/String;>.Mid<+Ljava/lang/Number;>.Leaf<-Ljava/lang/Integer;*>;",
    )
    .expect("parse multi-segment sig");
    let nested_ty = Type::from_sig_type(&sig_nested, &AHashMap::new());
    assert!(nested_ty.to_string().contains("pkg.Outer$Mid$Leaf"));
    for (wrapper, expected) in [
        ("java/lang/Boolean", Some(PrimitiveKind::Boolean)),
        ("java/lang/Byte", Some(PrimitiveKind::Byte)),
        ("java/lang/Short", Some(PrimitiveKind::Short)),
        ("java/lang/Character", Some(PrimitiveKind::Char)),
        ("java/lang/Integer", Some(PrimitiveKind::Int)),
        ("java/lang/Long", Some(PrimitiveKind::Long)),
        ("java/lang/Float", Some(PrimitiveKind::Float)),
        ("java/lang/Double", Some(PrimitiveKind::Double)),
        ("java/lang/String", None),
    ] {
        assert_eq!(
            ristretto_compiler::types::unboxed_primitive(wrapper),
            expected
        );
    }
    for t in [
        Type::Primitive(PrimitiveKind::Boolean),
        Type::Primitive(PrimitiveKind::Byte),
        Type::Primitive(PrimitiveKind::Short),
        Type::Primitive(PrimitiveKind::Char),
        Type::Primitive(PrimitiveKind::Int),
        Type::Primitive(PrimitiveKind::Long),
        Type::Primitive(PrimitiveKind::Float),
        Type::Primitive(PrimitiveKind::Double),
        Type::Void,
        Type::Null,
        Type::Error,
        Type::TypeVar(tv_t.clone()),
        Type::Array(Arc::new(Type::string())),
        Type::Class(inner_ct.clone()),
        intersection_ty,
    ] {
        assert_ne!(t.to_string(), "");
    }
    let mut lex_bag = ristretto_compiler::DiagnosticBag::new();
    let lex_stream = ristretto_compiler::lexer::lex(
        FileId(0),
        "int α\u{200C}9 = 1;",
        SourceVersion::Java25,
        &mut lex_bag,
    );
    assert!(!lex_bag.has_errors());
    assert!(lex_stream.tokens.len() >= 4);
    assert_eq!(TypeArg::unbounded().upper_bound(), Type::object());
    assert_eq!(
        TypeArg::Wildcard {
            upper: Some(Arc::new(Type::string())),
            lower: None
        }
        .upper_bound(),
        Type::string()
    );
    let _ = TypeArg::Wildcard {
        upper: Some(Arc::new(Type::TypeVar(tv_t))),
        lower: Some(Arc::new(Type::TypeVar(tv_u))),
    }
    .substitute(&sub_map);

    // Hierarchy default methods, array subtyping, LUB, assignability, castability, inference
    let mut h = MiniHierarchy::default();
    let base = Symbol::intern("pkg/Base");
    let sub = Symbol::intern("pkg/Sub");
    let iface = Symbol::intern("pkg/Iface");
    let fin = Symbol::intern("pkg/Final");
    h.supers.insert(base, Symbol::OBJECT);
    h.supers.insert(sub, base);
    h.supers.insert(fin, Symbol::OBJECT);
    h.ifaces.insert(base, SmallVec::from([iface]));
    h.type_params
        .insert(base, SmallVec::from([Symbol::intern("T")]));
    h.type_params
        .insert(sub, SmallVec::from([Symbol::intern("T")]));
    h.interfaces.insert(iface);
    h.finals.insert(fin);

    assert!(h.has_type_params(base));
    assert_eq!(h.type_param_bounds(base).len(), 1);
    assert!(h.super_class_type(sub).is_some());
    assert_eq!(h.interface_types(base).len(), 1);
    assert_eq!(h.cached_is_erased_subtype(sub, base), None);

    assert!(is_primitive_widening(
        PrimitiveKind::Byte,
        PrimitiveKind::Double
    ));
    assert_eq!(
        unary_numeric_promotion(PrimitiveKind::Char),
        PrimitiveKind::Int
    );
    assert_eq!(
        binary_numeric_promotion(PrimitiveKind::Int, PrimitiveKind::Float),
        PrimitiveKind::Float
    );
    assert!(is_erased_subtype(
        &h,
        Symbol::intern("[I"),
        Symbol::CLONEABLE
    ));
    assert!(is_erased_subtype(
        &h,
        Symbol::intern("[I"),
        Symbol::SERIALIZABLE
    ));
    assert!(is_erased_subtype(
        &h,
        Symbol::intern("[I"),
        Symbol::intern("[I")
    ));
    assert!(!is_erased_subtype(
        &h,
        Symbol::intern("[I"),
        Symbol::intern("[J")
    ));
    assert!(is_erased_subtype(
        &h,
        Symbol::intern("[Lpkg/Sub;"),
        Symbol::intern("[Lpkg/Base;")
    ));
    assert!(!is_erased_subtype(&h, Symbol::intern("[I"), base));
    assert!(is_erased_subtype(&h, sub, iface));
    assert!(!is_erased_subtype(&h, fin, iface));

    let sub_ct = ClassType::parameterized(sub, vec![TypeArg::Exact(Type::string())]);
    assert!(project_supertype(&h, &sub_ct, iface).is_some());
    assert!(project_supertype(&h, &ClassType::raw(sub), base).is_some());
    assert!(project_supertype(&h, &ClassType::simple(fin), iface).is_none());
    let _ = build_type_param_subst(&h, &inner_ct);

    assert!(is_assignable(&h, &Type::class_sym(base), &Type::Null));
    assert!(is_castable(
        &h,
        &Type::class_sym(base),
        &Type::class_sym(sub)
    ));
    assert!(!is_castable(
        &h,
        &Type::class_sym(fin),
        &Type::class_sym(base)
    ));
    let _ = lub(&h, &Type::class_sym(sub), &Type::class_sym(fin));
    let _ = lub(
        &h,
        &Type::Primitive(PrimitiveKind::Boolean),
        &Type::Primitive(PrimitiveKind::Int),
    );
    let _ = lub(
        &h,
        &Type::Array(Arc::new(Type::class_sym(sub))),
        &Type::Array(Arc::new(Type::class_sym(base))),
    );
    let _ = lub(
        &h,
        &Type::Array(Arc::new(Type::Primitive(PrimitiveKind::Int))),
        &Type::Array(Arc::new(Type::string())),
    );
    let _ = ristretto_compiler::types::hierarchy::type_arg_contained_by(
        &h,
        &TypeArg::Exact(Type::class_sym(sub)),
        &TypeArg::Wildcard {
            upper: Some(Arc::new(Type::class_sym(base))),
            lower: None,
        },
    );
    let _ = ristretto_compiler::types::hierarchy::type_arg_contained_by(
        &h,
        &TypeArg::Exact(Type::class_sym(base)),
        &TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(Type::class_sym(sub))),
        },
    );
    let _ = ristretto_compiler::types::hierarchy::type_arg_contained_by(
        &h,
        &TypeArg::Wildcard {
            upper: Some(Arc::new(Type::class_sym(sub))),
            lower: None,
        },
        &TypeArg::unbounded(),
    );

    // InferenceContext & infer_diamond_type_args
    let t_sym = Symbol::intern("T");
    let u_sym = Symbol::intern("U");
    let first_tv_plain = Type::TypeVar(TypeVar {
        name: t_sym,
        owner: Symbol::EMPTY,
        upper_bound: Arc::new(Type::object()),
        lower_bound: None,
        capture_id: 0,
    });
    let second_tv_plain = Type::TypeVar(TypeVar {
        name: u_sym,
        owner: Symbol::EMPTY,
        upper_bound: Arc::new(first_tv_plain.clone()),
        lower_bound: None,
        capture_id: 0,
    });
    let mut ictx =
        InferenceContext::new([(t_sym, Type::object()), (u_sym, first_tv_plain.clone())]);
    assert!(ictx.is_var(t_sym));
    assert!(!ictx.is_constrained(t_sym));
    ictx.constrain_subtype(
        &h,
        &Type::Intersection(Arc::from(vec![
            Type::class_sym(sub),
            Type::class_sym(iface),
        ])),
        &first_tv_plain,
    );
    ictx.constrain_subtype(
        &h,
        &Type::Array(Arc::new(Type::string())),
        &Type::Array(Arc::new(first_tv_plain.clone())),
    );
    ictx.constrain_return(
        &h,
        &Type::Array(Arc::new(second_tv_plain.clone())),
        &Type::Array(Arc::new(Type::string())),
    );
    ictx.constrain_subtype(
        &h,
        &Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(Type::class_sym(sub))),
                lower: Some(Arc::new(Type::class_sym(sub))),
            }],
        )),
        &Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Exact(second_tv_plain)],
        )),
    );
    ictx.constrain_subtype(
        &h,
        &Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(Type::class_sym(sub))),
                lower: None,
            }],
        )),
        &Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Wildcard {
                upper: Some(Arc::new(first_tv_plain.clone())),
                lower: None,
            }],
        )),
    );
    ictx.constrain_subtype(
        &h,
        &Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(Type::class_sym(base))),
            }],
        )),
        &Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Wildcard {
                upper: None,
                lower: Some(Arc::new(first_tv_plain.clone())),
            }],
        )),
    );
    let resolved = ictx.resolve(&h);
    assert!(resolved.contains_key(&t_sym));

    let diamond = infer_diamond_type_args(
        &h,
        base,
        &[(t_sym, Type::object())],
        std::slice::from_ref(&first_tv_plain),
        &[Type::string()],
        Some(&Type::Class(ClassType::parameterized(
            base,
            vec![TypeArg::Exact(Type::string())],
        ))),
    );
    assert_eq!(diamond.len(), 1);
}

#[derive(Debug)]
struct GeneratingHost {
    generate: bool,
}

impl AnnotationProcessorHost for GeneratingHost {
    fn process_round(
        &self,
        units: &[CompilationUnit],
        _options: &CompilerOptions,
    ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
        let already_generated = units.iter().any(|u| {
            u.package
                .as_ref()
                .is_some_and(|p| p.name.to_internal() == "gen")
        });
        if self.generate && !already_generated {
            Ok(vec![SourceUnit::from_class_name(
                "gen.Generated",
                "package gen; public class Generated { public static int val() { return 7; } }",
            )])
        } else {
            Ok(Vec::new())
        }
    }
}

#[test]
fn driver_fast_exit_annotation_host_parallel_and_modules() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    let dir = tempdir().expect("tempdir");
    // Create 16 source files to exercise Rayon parallel lex/parse (`>=4`) and parallel class write (`>=16`)
    let mut paths = Vec::new();
    for i in 0..16 {
        let p = dir.path().join(format!("C{i}.java"));
        std::fs::write(&p, format!("public class C{i} {{ int x = {i}; }}")).expect("write");
        paths.push(p);
    }

    let out_dir = dir.path().join("out_normal");
    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(out_dir.clone()),
        source_files: paths.clone(),
        nowarn: true,
        warnings_as_errors: true,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts.clone(), cp.clone())
        .with_vfs(Arc::new(NativeFileSystem))
        .with_annotation_host(Arc::new(GeneratingHost { generate: true }));
    assert!(compiler.options().nowarn);
    assert!(compiler.classpath().java_home().is_some());
    let output = compiler.compile_files().expect("compile_files with host");
    assert!(output.classes.contains_key("gen.Generated"));
    assert!(out_dir.join("C15.class").is_file());

    // Annotation host generating empty vec
    let compiler_empty_host = Compiler::with_classpath(opts.clone(), cp.clone())
        .with_annotation_host(Arc::new(GeneratingHost { generate: false }));
    let _ = compiler_empty_host.compile_files().expect("empty host");

    // compile_sources with annotation host generating extra unit
    let out_src = compiler
        .compile_sources(&[
            SourceUnit::new("S0.java", "class S0 {}"),
            SourceUnit::new("S1.java", "class S1 {}"),
            SourceUnit::new("S2.java", "class S2 {}"),
            SourceUnit::new("S3.java", "class S3 {}"),
        ])
        .expect("compile_sources with host");
    assert!(out_src.classes.contains_key("gen.Generated"));

    // Fast-exit with `-d` + annotation host (16 files -> parallel batch write)
    let fast_out = dir.path().join("out_fast");
    opts.output_dir = Some(fast_out.clone());
    let fast_compiler = Compiler::with_classpath(opts.clone(), cp.clone())
        .with_annotation_host(Arc::new(GeneratingHost { generate: true }));
    let _ = fast_compiler
        .compile_files_fast_exit()
        .expect("fast_exit with -d + host");
    assert!(fast_out.join("gen/Generated.class").is_file());

    // Fast-exit WITHOUT `-d` (writes beside sources, parallel >= 16)
    opts.output_dir = None;
    let fast_beside = Compiler::with_classpath(opts, cp.clone());
    let _ = fast_beside
        .compile_files_fast_exit()
        .expect("fast_exit beside sources");
    assert!(dir.path().join("C0.class").is_file());

    // Fast-exit error paths: empty source_files, proc without host, compilation error
    let empty_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        ..CompilerOptions::default()
    };
    let empty_comp = Compiler::with_classpath(empty_opts, cp.clone());
    assert!(empty_comp.compile_files_fast_exit().is_err());
    assert!(empty_comp.compile_paths(&[]).is_err());

    let mut proc_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![paths[0].clone()],
        ..CompilerOptions::default()
    };
    proc_opts.plugins.push("Plug".to_string());
    let proc_comp = Compiler::with_classpath(proc_opts, cp.clone());
    assert!(matches!(
        proc_comp.compile_files_fast_exit(),
        Err(Error::AnnotationProcessingRequired(_))
    ));
    assert!(matches!(
        proc_comp.compile_paths(&[paths[0].clone()]),
        Err(Error::AnnotationProcessingRequired(_))
    ));

    let bad_path = dir.path().join("Bad.java");
    std::fs::write(&bad_path, "class Bad { int x = \"oops\"; }").expect("write bad");
    let bad_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_files: vec![bad_path],
        nowarn: true,
        warnings_as_errors: true,
        ..CompilerOptions::default()
    };
    let bad_comp = Compiler::with_classpath(bad_opts, cp.clone());
    assert!(matches!(
        bad_comp.compile_files_fast_exit(),
        Err(Error::CompilationFailed { .. })
    ));

    // Multi-module `--module-source-path` in both compile_files and compile_files_fast_exit
    let mroot = dir.path().join("msrc");
    let mpkg = mroot.join("my.mod").join("demo");
    std::fs::create_dir_all(&mpkg).expect("mkdir mpkg");
    std::fs::write(mroot.join("my.mod/module-info.java"), "module my.mod {}").expect("descriptor");
    let mfile = mpkg.join("ModMain.java");
    std::fs::write(&mfile, "package demo; public class ModMain {}").expect("write mfile");
    let m_out1 = dir.path().join("mout1");
    let m_out2 = dir.path().join("mout2");
    let m_opts1 = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_source_path: vec![mroot.clone()],
        output_dir: Some(m_out1.clone()),
        source_files: vec![mfile.clone()],
        ..CompilerOptions::default()
    };
    let _ = Compiler::with_classpath(m_opts1, cp.clone())
        .compile_files()
        .expect("multi-module compile_files");
    assert!(m_out1.join("my.mod/demo/ModMain.class").is_file());

    let m_opts2 = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_source_path: vec![mroot],
        output_dir: Some(m_out2.clone()),
        source_files: vec![mfile],
        ..CompilerOptions::default()
    };
    let _ = Compiler::with_classpath(m_opts2, cp)
        .compile_files_fast_exit()
        .expect("multi-module fast_exit");
    assert!(m_out2.join("my.mod/demo/ModMain.class").is_file());
}

#[test]
fn classpath_index_jar_jmod_dir_bootclasspath_rtjar_and_ct_sym() {
    let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    // Emit a real `.class` file to pack into synthetic JAR, JMOD, dir, and fake Java 8 rt.jar
    let emitted_output = compiler
        .compile_sources(&[SourceUnit::new(
            "Lib.java",
            "package mylib; public class Lib { public static int fortyTwo() { return 42; } }",
        )])
        .expect("compile Lib");
    let lib_bytes = emitted_output
        .classes
        .get("mylib.Lib")
        .expect("Lib bytes")
        .clone();

    let dir = tempdir().expect("tempdir");

    // 1. Synthetic JAR (with a META-INF entry that should be skipped)
    let jar_path = dir.path().join("mylib.jar");
    {
        let f = std::fs::File::create(&jar_path).expect("create jar");
        let mut zw = zip::ZipWriter::new(f);
        zw.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())
            .expect("manifest");
        zw.write_all(b"Manifest-Version: 1.0\n").expect("write");
        zw.start_file(
            "META-INF/versions/17/mylib/Lib.class",
            SimpleFileOptions::default(),
        )
        .expect("mr");
        zw.write_all(&lib_bytes).expect("write");
        zw.start_file("mylib/Lib.class", SimpleFileOptions::default())
            .expect("entry");
        zw.write_all(&lib_bytes).expect("write");
        zw.finish().expect("finish jar");
    }

    // 2. Synthetic JMOD (`JM\x01\x00` header + `classes/mylib/Lib.class`)
    let mod_dir = dir.path().join("jmods");
    std::fs::create_dir_all(&mod_dir).expect("mkdir jmods");
    let jmod_path = mod_dir.join("my.jmod");
    {
        let mut zip_buf = Vec::new();
        {
            let mut zw = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_buf));
            zw.start_file("classes/mylib/Lib.class", SimpleFileOptions::default())
                .expect("jmod class");
            zw.write_all(&lib_bytes).expect("write");
            zw.finish().expect("finish jmod zip");
        }
        let mut jmod_bytes = b"JM\x01\x00".to_vec();
        jmod_bytes.extend_from_slice(&zip_buf);
        std::fs::write(&jmod_path, jmod_bytes).expect("write jmod");
    }

    // 3. Exploded class dir
    let classes_dir = dir.path().join("classes");
    std::fs::create_dir_all(classes_dir.join("mylib")).expect("mkdir classes");
    std::fs::write(classes_dir.join("mylib/Lib.class"), &lib_bytes).expect("write class");

    // Test ClassPathIndex::empty & Debug
    let empty = ClassPathIndex::empty();
    assert!(format!("{empty:?}").contains("ClassPathIndex"));
    assert!(empty.java_home().is_none());
    assert!(!empty.has_class("java/lang/Object"));
    assert!(empty.load_class("java/lang/Object").is_none());
    assert!(empty.load_module_info("java.base").is_none());
    assert!(empty.has_package("java/lang"));
    assert!(!empty.has_package("no/such/pkg"));

    // Test bootclasspath + module-path (directory with .jmod + exploded dir) + jar
    let opts = CompilerOptions {
        boot_class_path: vec![jar_path.clone()],
        class_path: vec![classes_dir],
        module_path: vec![mod_dir, jmod_path],
        ..CompilerOptions::default()
    };
    let idx = ClassPathIndex::from_options(&opts).expect("from_options");
    assert!(idx.has_class("mylib/Lib"));
    assert!(idx.load_class("mylib/Lib").is_some());
    assert!(idx.has_package("mylib"));
    assert!(
        idx.list_package_classes("mylib")
            .contains(&"mylib/Lib".to_string())
    );

    // Test Java 8 fake JAVA_HOME (`jre/lib/rt.jar` + `jre/lib/ext/extra.jar`)
    let fake_jdk8 = dir.path().join("jdk8");
    std::fs::create_dir_all(fake_jdk8.join("jre/lib/ext")).expect("mkdir jdk8");
    std::fs::copy(&jar_path, fake_jdk8.join("jre/lib/rt.jar")).expect("copy rt.jar");
    std::fs::copy(&jar_path, fake_jdk8.join("jre/lib/ext/extra.jar")).expect("copy ext");
    let idx8 = ClassPathIndex::from_options(&CompilerOptions {
        java_home: Some(fake_jdk8),
        ..CompilerOptions::default()
    })
    .expect("jdk8 layout");
    assert!(idx8.has_class("mylib/Lib"));

    // Test JImage module exports & non-java.base lookup (`java.sql` / `java.xml`)
    // Fresh index: call `load_class` BEFORE `has_class` to cover lazy JImage indexing inside `load_class_uncached`
    let jdk_idx_fresh = ClassPathIndex::from_options(&CompilerOptions {
        java_home: Some(jdk_home.clone()),
        ..CompilerOptions::default()
    })
    .expect("fresh jdk25 index");
    assert!(
        jdk_idx_fresh
            .load_class("com/nonexistent/MissingPkg")
            .is_none()
    );
    assert!(
        jdk_idx_fresh
            .load_class("java/lang/NoSuchBaseClass99")
            .is_none()
    );
    assert!(
        jdk_idx_fresh
            .load_class("javax/xml/parsers/DocumentBuilder")
            .is_some()
    );

    // Fresh index: call `list_package_classes` on a non-indexed JImage
    let jdk_idx_pkg = ClassPathIndex::from_options(&CompilerOptions {
        java_home: Some(jdk_home.clone()),
        ..CompilerOptions::default()
    })
    .expect("pkg jdk25 index");
    assert_ne!(
        jdk_idx_pkg.list_package_classes("java/sql"),
        [] as [String; 0]
    );

    // Default JAVA_HOME auto-discovery (`java_home: None`)
    let _ = ClassPathIndex::from_options(&CompilerOptions::default());

    // Unsupported `--release` against fake JDK dirs with `version.txt` and `jre/lib/rt.jar`
    let fake_vtxt = dir.path().join("jdk_vtxt");
    std::fs::create_dir_all(&fake_vtxt).expect("mkdir vtxt");
    std::fs::write(fake_vtxt.join("version.txt"), "21.0.2").expect("write vtxt");
    assert!(
        ClassPathIndex::from_options(&CompilerOptions {
            java_home: Some(fake_vtxt),
            release: Some(SourceVersion::Java11),
            source_version: SourceVersion::Java11,
            target_version: TargetVersion(SourceVersion::Java11),
            ..CompilerOptions::default()
        })
        .is_err()
    );
    let fake_rt8 = dir.path().join("jdk_rt8_rel");
    std::fs::create_dir_all(fake_rt8.join("jre/lib")).expect("mkdir rt8");
    std::fs::write(fake_rt8.join("jre/lib/rt.jar"), b"not-a-zip").expect("write rt8");
    assert!(
        ClassPathIndex::from_options(&CompilerOptions {
            java_home: Some(fake_rt8),
            release: Some(SourceVersion::Java17),
            source_version: SourceVersion::Java17,
            target_version: TargetVersion(SourceVersion::Java17),
            ..CompilerOptions::default()
        })
        .is_err()
    );

    let jdk_idx = ClassPathIndex::from_options(&CompilerOptions {
        java_home: Some(jdk_home.clone()),
        ..CompilerOptions::default()
    })
    .expect("jdk25 index");
    assert!(jdk_idx.has_class("java/lang/String"));
    assert!(!jdk_idx.has_class("java/lang/NoSuchClass99999"));
    assert!(!jdk_idx.has_class("com/nonexistent/Missing"));
    assert!(jdk_idx.has_class("javax/xml/parsers/DocumentBuilder"));
    assert!(
        jdk_idx
            .load_class("javax/xml/parsers/DocumentBuilder")
            .is_some()
    );
    assert!(jdk_idx.has_package("java/util"));
    assert_ne!(
        jdk_idx.module_exported_packages("java.sql"),
        [] as [String; 0]
    );
    assert!(jdk_idx.load_module_info("java.base").is_some());
    assert!(jdk_idx.load_module_info("java.base").is_some()); // cached hit

    // Test ct.sym `--release 17` module info + package listing
    let ct_idx = ClassPathIndex::from_options(&CompilerOptions {
        java_home: Some(jdk_home.clone()),
        release: Some(SourceVersion::Java17),
        source_version: SourceVersion::Java17,
        target_version: TargetVersion(SourceVersion::Java17),
        ..CompilerOptions::default()
    })
    .expect("ct.sym index");
    assert!(ct_idx.has_class("java/lang/String"));
    assert!(ct_idx.has_package("java/lang"));
    assert_ne!(ct_idx.list_package_classes("java/util"), [] as [String; 0]);
    assert!(ct_idx.load_module_info("java.base").is_some());
    assert_ne!(
        ct_idx.module_exported_packages("java.sql"),
        [] as [String; 0]
    );
}

#[test]
fn workspace_exhaustive_lsp_queries_and_ast_walkers() {
    let Some(cp) = shared_classpath() else {
        return;
    };
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };

    let mem_vfs = MemoryFileSystem::new();
    let rich_src = r#"// line comment
/* block comment */
/** javadoc comment */
package demo;

import java.util.*;

interface Greeter extends Runnable {
    String greet();
}

enum Color {
    RED, GREEN;
    int code() { return ordinal(); }
}

@interface Tag {
    String value() default "";
}

record Pair(int a, String b) {
    Pair {
        if (a < 0) {
            throw new IllegalArgumentException("neg");
        }
    }
    int sum() { return a + b.length(); }
}

public class Rich implements Greeter {
    static int STATIC_VAL = 10;
    int fieldVal = 1;
    { fieldVal = 2; }

    public Rich(int x) {
        this.fieldVal = x;
    }

    class Inner {}

    @Override
    public void run() {}

    @Override
    public String greet() { return "hi"; }

    public <T extends Number & Comparable<T>> int walkAll(List<? extends Number> nums, List<? super Integer> out, String[] arr) {
        int acc = arr.length + STATIC_VAL + fieldVal;
        char ch = 'x';
        String tb = """
                text
                """;
        double d = 1.5;
        if (acc > 0) {
            acc += 1;
        } else {
            acc -= 1;
        }
        while (acc < 0) {
            acc++;
        }
        do {
            acc++;
        } while (false);
        for (int i = 0; i < 2; i++) {
            acc += i;
        }
        int k = 0;
        for (k = 0; k < 1; k++) {
            acc += k;
        }
        for (String s : arr) {
            acc += s.length();
        }
        try {
            synchronized (this) {
                assert acc >= 0 : "non-negative";
            }
        } catch (IllegalArgumentException | IllegalStateException ex) {
            acc = 0;
        } finally {
            acc += 0;
        }
        label1:
        switch (acc) {
            case 1 -> acc = 2;
            case 2 -> { acc = 3; }
            case 3 -> throw new RuntimeException("boom");
            default -> acc = 4;
        }
        switch (acc) {
            case 1:
                acc = 2;
                break;
            default:
                acc = 5;
        }
        int swExpr = switch (acc) {
            case 1 -> 10;
            case 2 -> { yield 20; }
            case 3 -> throw new RuntimeException("sw");
            default -> 30;
        };
        int swClassic = switch (acc) {
            case 1:
                yield 1;
            default:
                yield 2;
        };
        Object obj = new Rich(1).new Inner();
        int[][] mat = new int[2][];
        int[] initArr = {1, 2, 3};
        int elem = initArr[0];
        boolean isStr = obj instanceof String;
        String castStr = isStr ? (String) obj : tb;
        Runnable r1 = () -> acc_noop();
        Runnable r2 = () -> { acc_noop(); };
        java.util.function.Supplier<String> sup = castStr::toString;
        Greeter g = this;
        Color c = Color.RED;
        Pair p = new Pair(1, "ok");
        Tag t = null;
        return acc + swExpr + swClassic + elem + mat.length + ch + (int) d + sup.get().length() + g.greet().length() + c.code() + p.sum() + (t == null ? 0 : 1);
    }

    void acc_noop() {}
}
"#;
    let compact_src = "void main() { int x = 1; int y = x + 2; }\n";
    let mod_src = "// module\nmodule demo.mod { requires static java.base; }\n";
    mem_vfs.set_text("Rich.java", rich_src);

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        ..CompilerOptions::default()
    };
    let mut ws = Workspace::new(opts, Arc::new(mem_vfs)).expect("Workspace::new");
    ws.load_file("Rich.java").expect("load_file");
    assert!(ws.load_file("Missing.java").is_err());
    ws.set_file("Compact.java", compact_src);
    ws.set_file("module-info.java", mod_src);
    ws.set_file(
        "MemberComplete.java",
        "class MC { void f(Rich r) { Rich. } void g(Rich r) { r. } }",
    );
    ws.set_file(
        "ErrHover.java",
        "class ErrHover { int m() { int a = 42; return unknownVar; } }",
    );

    let analysis = ws.analysis();
    let rich_id = analysis.file_id(Path::new("Rich.java")).expect("rich_id");
    let err_id = analysis
        .file_id(Path::new("ErrHover.java"))
        .expect("err_id");
    let err_src = analysis.file(err_id).expect("err file").text.clone();
    if let Some(p) = err_src.find("42") {
        let _ = analysis.hover_at(err_id, u32::try_from(p).expect("u32"));
    }
    if let Some(p) = err_src.find("unknownVar") {
        let _ = analysis.hover_at(err_id, u32::try_from(p).expect("u32"));
    }
    let compact_id = analysis
        .file_id(Path::new("Compact.java"))
        .expect("compact_id");
    let mod_id = analysis
        .file_id(Path::new("module-info.java"))
        .expect("mod_id");
    let mc_id = analysis
        .file_id(Path::new("MemberComplete.java"))
        .expect("mc_id");

    assert!(analysis.file(rich_id).is_some());
    assert!(analysis.file(FileId(999)).is_none());
    let _ = analysis.all_diagnostics();

    // Document symbols across ordinary, compact, modular, and invalid FileId
    assert_ne!(
        analysis.document_symbols(rich_id),
        [] as [ristretto_compiler::DocumentSymbol; 0]
    );
    assert_ne!(
        analysis.document_symbols(compact_id),
        [] as [ristretto_compiler::DocumentSymbol; 0]
    );
    assert_eq!(
        analysis.document_symbols(mod_id),
        [] as [ristretto_compiler::DocumentSymbol; 0]
    );
    assert_eq!(
        analysis.document_symbols(FileId(999)),
        [] as [ristretto_compiler::DocumentSymbol; 0]
    );

    // Semantic tokens across ordinary, compact, modular, and invalid FileId
    assert_ne!(
        analysis.semantic_tokens(rich_id),
        [] as [ristretto_compiler::SemanticToken; 0]
    );
    assert_ne!(
        analysis.semantic_tokens(compact_id),
        [] as [ristretto_compiler::SemanticToken; 0]
    );
    assert_ne!(
        analysis.semantic_tokens(mod_id),
        [] as [ristretto_compiler::SemanticToken; 0]
    );
    assert_eq!(
        analysis.semantic_tokens(FileId(999)),
        [] as [ristretto_compiler::SemanticToken; 0]
    );

    // Hover, type_at, definition_at, references over diverse expressions
    for needle in [
        "arr.length",
        "STATIC_VAL",
        "fieldVal",
        "Color.RED",
        "g.greet()",
        "p.sum()",
        "new Pair(1, \"ok\")",
        "acc += 1",
    ] {
        if let Some(pos) = rich_src.find(needle) {
            let off = u32::try_from(pos).expect("u32");
            let _ = analysis.type_at(rich_id, off);
            let _ = analysis.hover_at(rich_id, off);
            let _ = analysis.definition_at(rich_id, off);
            let _ = analysis.references(rich_id, off);
        }
    }
    // Hover on Color (enum type) & Rich (class type)
    if let Some(pos) = rich_src.find("Color.RED") {
        let off = u32::try_from(pos + 1).expect("u32");
        let _ = analysis.hover_at(rich_id, off);
        let _ = analysis.definition_at(rich_id, off);
    }
    assert_eq!(analysis.references(FileId(999), 0), [] as [Span; 0]);

    // Completions: static after `Rich.`, instance after `r.`, general, and invalid FileId
    let mc_src = analysis.file(mc_id).expect("mc").text.clone();
    let static_dot = u32::try_from(mc_src.find("Rich.").expect("Rich.") + 5).expect("u32");
    let inst_dot = u32::try_from(mc_src.find("r.").expect("r.") + 2).expect("u32");
    assert_ne!(
        analysis.completions_at(mc_id, static_dot),
        [] as [ristretto_compiler::CompletionItem; 0]
    );
    assert_ne!(
        analysis.completions_at(mc_id, inst_dot),
        [] as [ristretto_compiler::CompletionItem; 0]
    );
    assert_ne!(
        analysis.completions_at(rich_id, 0),
        [] as [ristretto_compiler::CompletionItem; 0]
    );
    assert_eq!(
        analysis.completions_at(FileId(999), 0),
        [] as [ristretto_compiler::CompletionItem; 0]
    );

    // Also cover `Workspace::with_classpath` + `remove_file`
    let mut ws2 = Workspace::with_classpath(CompilerOptions::default(), cp);
    ws2.set_file("Tmp.java", "class Tmp {}");
    assert!(ws2.remove_file(Path::new("Tmp.java")));
}
