use super::{file_options, run};
use crate::harness::{
    assert_compiles_ok, compile_and_run_jvm, make_compiler, openjdk_25_home, run_verified,
    shared_classpath, source_error,
};
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion,
};
use std::{fs, io::Write};

#[track_caller]
fn assert_error(
    result: ristretto_compiler::Result<ristretto_compiler::CompileOutput>,
    expected: &str,
) {
    let rendered = source_error(result);
    // A syntax error can trigger recovery diagnostics. Require the specific error under test.
    assert!(
        rendered.lines().any(|line| line == expected),
        "expected {expected}\n{rendered}"
    );
}

#[track_caller]
fn reject_with(compiler: &Compiler, cases: &[(&str, &str)]) {
    for &(source, expected) in cases {
        assert_error(
            compiler.compile_sources(&[SourceUnit::new("Main.java", source)]),
            expected,
        );
    }
}

#[track_caller]
fn reject(cases: &[(&str, &str)]) {
    if let Some(compiler) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Annotated,
        ColorMode::Never,
    ) {
        reject_with(&compiler, cases);
    }
}

fn accept(source: &str) {
    assert_compiles_ok(&[("Main.java", source)]);
}

#[test]
fn record_pattern_instantiates_generic_component_before_null_test() {
    run(
        r#"record Box<A>(A a) {}
        class Main {
            static String read(Box<String> b) {
                return switch (b) { case Box(String s) -> s; };
            }
            static boolean narrow(Box<Object> b) {
                return b instanceof Box(String s);
            }
            public static void main(String[] args) {
                System.out.println(read(new Box<String>(null)));
                System.out.println(read(new Box<String>("value")));
                System.out.print(narrow(new Box<Object>(null)));
            }
        }"#,
        "null\nvalue\nfalse",
    );
}

#[test]
fn var_as_java8_type_name() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let v = SourceVersion::Java8;
    let compiler =
        make_compiler(v, Some(v), ErrorFormat::Classic, ColorMode::Never).expect("release 8");
    let source = "class var { int x = 42; }
        class Main {
            static var f = new var();
            public static void main(String[] a) {
                var local = f;
                System.out.println(f.x);
                System.out.print(local.x);
            }
        }";
    let out = compiler
        .compile_sources(&[SourceUnit::new("Main.java", source)])
        .expect("Java 8 class named var");
    assert_eq!("42\n42", run_verified(home, &out.classes, "Main"));
}

#[test]
fn var_only_in_inference_contexts() {
    reject(&[
        (
            "class Main { static var x = 1; }",
            "error[J0002]: 'var' is not allowed here",
        ),
        ("class var {}", "error[J0002]: 'var' is not allowed here"),
        (
            "class Main { java.util.function.IntBinaryOperator op = (var x, int y) -> x+y; }",
            "error[J0002]: cannot mix 'var' and explicitly typed lambda parameters",
        ),
        (
            "class Main { void f(){ var x = 1, y = 2; } }",
            "error[J0002]: invalid 'var' declarator",
        ),
        (
            "class Main { var f() {return 1;} }",
            "error[J0002]: 'var' is not allowed here",
        ),
        (
            "class Main { void f(var a) {} }",
            "error[J0002]: 'var' is not allowed here",
        ),
        (
            "class Main { void f() { var[] x = new int[1]; } }",
            "error[J0002]: 'var' is not allowed here",
        ),
    ]);
    accept(
        "class Main { void f() { var x = 1; for (var y : new int[]{x}) {} java.util.function.IntUnaryOperator op = (var i) -> i; } }",
    );
}

#[test]
fn signature_polymorphic_varhandle_method_references() {
    let source =
        include_str!("../../../tests/conformance/api/invoke/varhandle/reflection/Test.java");
    if let Some(out) = compile_and_run_jvm(&[("Test.java", source)], "Test") {
        assert!(out.contains("reflected get cause:"), "{out}");
    }
}

#[test]
fn array_creation_dimension_forms() {
    reject(&[
        (
            "class Main { int[] a = new int[]; }",
            "error[J0002]: array dimension missing",
        ),
        (
            "class Main { int[][] a = new int[][2]; }",
            "error[J0002]: array dimension after empty dimension",
        ),
        (
            "class Main { int[] a = new int[2]{2,1}; }",
            "error[J0002]: array creation with both dimension expressions and initialization",
        ),
    ]);
    accept("class Main { int[][] a = new int[2][]; int[][] b = new int[][]{{1},{2,}}; }");
}

#[test]
fn void_formal_parameters() {
    reject(&[
        (
            "class Main { static void f(void a) {} }",
            "error[J0002]: type expected",
        ),
        (
            "class Main { Main(void x){} }",
            "error[J0002]: type expected",
        ),
        (
            "class Main { void f(void[] x){} }",
            "error[J0002]: type expected",
        ),
    ]);
    accept("class Main { void f(){} Class<?> c = void.class; }");
}

#[test]
fn implicit_processor_registration_in_classpath_jar() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("processor.jar");
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).expect("archive"));
    zip.start_file(
        "META-INF/services/javax.annotation.processing.Processor",
        zip::write::SimpleFileOptions::default(),
    )
    .expect("service");
    zip.write_all(b"pkg.Generator\n").expect("registration");
    zip.finish().expect("close");
    let mut opts = CompilerOptions {
        class_path: vec![path],
        ..CompilerOptions::default()
    };
    assert!(opts.requires_jvm_for_jdk(SourceVersion::Java22));
    assert!(!opts.requires_jvm_for_jdk(SourceVersion::Java23));
    opts.proc_mode = ristretto_compiler::ProcMode::None;
    assert!(!opts.requires_jvm_for_jdk(SourceVersion::Java17));
}

#[test]
fn system_modules_require_resolution() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let unit = SourceUnit::new(
        "Main.java",
        "import jdk.incubator.vector.IntVector; class Main { Object x = IntVector.class; }",
    );
    let mut opts = CompilerOptions {
        error_format: ErrorFormat::Annotated,
        color_mode: ColorMode::Never,
        java_home: Some(home.clone()),
        ..CompilerOptions::default()
    };
    let result = Compiler::new(opts.clone())
        .expect("default graph")
        .compile_sources(std::slice::from_ref(&unit));
    assert_error(
        result,
        "error[J0120]: jdk.incubator.vector.IntVector is not visible",
    );
    opts.add_modules.push("jdk.incubator.vector".into());
    Compiler::new(opts)
        .expect("extended graph")
        .compile_sources(&[unit])
        .expect("added module");
}

#[test]
fn explicit_empty_sourcepath_disables_classpath_sources() {
    if openjdk_25_home().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::write(dir.join("Dep.java"), "class Dep {}").expect("dep");
    fs::write(dir.join("Use.java"), "class Use { Dep dep; }").expect("use");
    for args in [&["-sourcepath", ""][..], &["--source-path="]] {
        let mut opts = CompilerOptions::parse_javac_args_with_defaults(file_options(dir), args)
            .expect("options");
        opts.error_format = ErrorFormat::Annotated;
        opts.color_mode = ColorMode::Never;
        assert_error(
            Compiler::new(opts).expect("compiler").compile_files(),
            "error[J0110]: cannot resolve type `Dep`",
        );
        assert!(!dir.join("Dep.class").exists());
    }
}

#[test]
fn archive_source_roots() {
    if openjdk_25_home().is_none() {
        return;
    }
    for archive in ["src.jar", "src.zip"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path();
        fs::write(dir.join("Use.java"), "class Use { pkg.Dep dep; }").expect("use");
        let path = dir.join(archive);
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).expect("archive"));
        for (name, src) in [
            (
                "pkg/Dep.java",
                "package pkg; public class Dep extends Base {}",
            ),
            ("pkg/Base.java", "package pkg; class Base {}"),
            ("Unused.java", "invalid"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .expect("entry");
            zip.write_all(src.as_bytes()).expect("source");
        }
        zip.finish().expect("close");
        let vfs = ristretto_compiler::MemoryFileSystem::new();
        vfs.set_bytes("source.jar", fs::read(&path).expect("read archive"));
        let memory_options = CompilerOptions {
            source_path: vec!["source.jar".into()],
            ..CompilerOptions::default()
        };
        let output =
            Compiler::with_classpath(memory_options, shared_classpath().expect("classpath"))
                .with_vfs(std::sync::Arc::new(vfs))
                .compile_sources(&[SourceUnit::new("Use.java", "class Use { pkg.Dep dep; }")])
                .expect("in-memory archive");
        assert!(output.classes.contains_key("pkg.Base"));
        let opts = CompilerOptions {
            source_path: vec![path],
            ..file_options(dir)
        };
        Compiler::new(opts)
            .expect("index")
            .compile_files()
            .expect("compile archive dependencies");
        for name in ["Use.class", "pkg/Dep.class", "pkg/Base.class"] {
            assert!(dir.join(name).is_file(), "{name}");
        }
    }
}

#[test]
fn module_directives_discover_service_and_provider_sources() {
    if openjdk_25_home().is_none() {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("pkg")).expect("package");
    fs::write(
        dir.join("pkg/Service.java"),
        "package pkg; public interface Service {}",
    )
    .expect("service");
    fs::write(
        dir.join("pkg/Impl.java"),
        "package pkg; public class Impl implements Runnable { public void run(){} }",
    )
    .expect("provider");
    let module = dir.join("module-info.java");
    fs::write(
        &module,
        "module demo { uses pkg.Service; provides java.lang.Runnable with pkg.Impl; }",
    )
    .expect("module");
    let opts = CompilerOptions {
        source_files: vec![module],
        source_path: vec![dir.to_owned()],
        ..file_options(dir)
    };
    Compiler::new(opts)
        .expect("index")
        .compile_files()
        .expect("module dependencies");
    assert!(dir.join("pkg/Service.class").exists());
    assert!(dir.join("pkg/Impl.class").exists());
}

fn reflection(target: &str, declarations: &str, body: &str, expected: &str) {
    run(
        &format!(
            "import java.lang.annotation.*; import java.lang.reflect.*;
        @Retention(RetentionPolicy.RUNTIME) @Target(ElementType.{target}) @interface A {{}}
        {declarations}
        class Main {{ public static void main(String[] args) throws Exception {{ {body} }} }}"
        ),
        expected,
    );
}

#[test]
fn enum_constant_field_annotations() {
    reflection(
        "FIELD",
        "enum T { @A X, Y }",
        r#"
        System.out.print(T.class.getField("X").isAnnotationPresent(A.class));
        System.out.print(T.class.getField("Y").isAnnotationPresent(A.class));"#,
        "truefalse",
    );
}

#[test]
fn record_component_type_annotations() {
    reflection(
        "TYPE_USE",
        "record T(@A String s) {}",
        r#"
        System.out.print(T.class.getRecordComponents()[0].getAnnotatedType().isAnnotationPresent(A.class));
        System.out.print(T.class.getDeclaredField("s").getAnnotatedType().isAnnotationPresent(A.class));
        System.out.print(T.class.getDeclaredMethod("s").getAnnotatedReturnType().isAnnotationPresent(A.class));
        System.out.print(T.class.getDeclaredConstructor(String.class).getAnnotatedParameterTypes()[0].isAnnotationPresent(A.class));"#,
        "truetruetruetrue",
    );
}

#[test]
fn type_path_excludes_package_qualifiers() {
    reflection(
        "TYPE_USE",
        "class Outer { class Inner<E> {} } class T { java.util.List<@A String> x; Outer.Inner<@A String> y; }",
        r#"
        AnnotatedParameterizedType t = (AnnotatedParameterizedType) T.class.getDeclaredField("x").getAnnotatedType();
        System.out.print(t.getAnnotatedActualTypeArguments()[0].isAnnotationPresent(A.class));
        AnnotatedParameterizedType y = (AnnotatedParameterizedType) T.class.getDeclaredField("y").getAnnotatedType();
        System.out.print(y.getAnnotatedActualTypeArguments()[0].isAnnotationPresent(A.class));"#,
        "truetrue",
    );
}

#[test]
fn array_element_annotation_depth_includes_declarator_dimensions() {
    reflection(
        "TYPE_USE",
        "class T { @A String[] x, y[]; }",
        r#"
        AnnotatedArrayType x = (AnnotatedArrayType) T.class.getDeclaredField("x").getAnnotatedType();
        AnnotatedArrayType y = (AnnotatedArrayType) T.class.getDeclaredField("y").getAnnotatedType();
        System.out.print(x.isAnnotationPresent(A.class));
        System.out.print(x.getAnnotatedGenericComponentType().isAnnotationPresent(A.class));
        AnnotatedArrayType inner = (AnnotatedArrayType)y.getAnnotatedGenericComponentType();
        System.out.print(inner.getAnnotatedGenericComponentType().isAnnotationPresent(A.class));"#,
        "falsetruetrue",
    );
}

#[test]
fn java_unicode_identifier_categories() {
    run(
        r"class Main { public static void main(String[] a){ int a\u0301 = 1; int \u20B9 = 2; int \u203F = 3; System.out.print(a\u0301 + \u20B9 + \u203F); } }",
        "6",
    );
    reject(&[
        (
            r"class Main { int \u0301x; }",
            "error[J0001]: illegal character: '\u{301}'",
        ),
        (
            r"class Main { int x\u00B2; }",
            "error[J0001]: illegal character: '\u{b2}'",
        ),
    ]);
}

#[test]
fn identifier_ignorable_characters() {
    run(
        r"cl\u200Cass Main { public static void main(String[] a){ int h\u200Ci = 2; System.out.print(hi); } }",
        "2",
    );
    reject(&[(
        r"class Main { int hi; int h\u200Ci; }",
        "error[J0101]: variable hi is already defined in class Main",
    )]);
    let source = r"h\u200Ci n\u0000ame";
    let mut diagnostics = ristretto_compiler::DiagnosticBag::new();
    let tokens = ristretto_compiler::lexer::lex(
        ristretto_compiler::FileId(0),
        source,
        SourceVersion::Java25,
        &mut diagnostics,
    );
    assert!(!diagnostics.has_errors());
    assert_eq!(tokens.tokens.len(), 3);
    for (token, (raw, spelling)) in tokens
        .tokens
        .iter()
        .zip([(r"h\u200Ci", "hi"), (r"n\u0000ame", "name")])
    {
        assert_eq!(token.range.slice(source), Some(raw));
        assert_eq!(tokens.text(*token, source), spelling);
    }
}

#[test]
fn boxed_compound_assignments_require_compatible_promoted_result() {
    reject(&[
        (
            "class Main { void f(){ Integer a = 1; a += 2L; } }",
            "error[J0200]: bad operand types for compound assignment: java.lang.Integer, long",
        ),
        (
            "class Main { void f(){ Short a = 1; a += 2; } }",
            "error[J0200]: bad operand types for compound assignment: java.lang.Short, int",
        ),
        (
            "class Main { void f(){ Integer a = 1; a &= 2L; } }",
            "error[J0200]: bad operand types for compound assignment: java.lang.Integer, long",
        ),
    ]);
    accept(
        "class Main { void f(){ short a = 1; a += 2; Integer b = 1; b += 2; b <<= 2L; Long c = 1L; c += 2; } }",
    );
}

#[test]
fn illegal_generic_class_literals() {
    reject(&[
        (
            "class Main { <A> Object f(){ return A.class; } }",
            "error[J0200]: cannot select from a type variable",
        ),
        (
            "class Main { Object x = java.util.List<String>.class; }",
            "error[J0200]: cannot select from parameterized type",
        ),
        (
            "class Main<T> { Object x = T[].class; }",
            "error[J0200]: cannot select from a type variable",
        ),
    ]);
    accept("class Main<T> { Object x = java.util.List[].class; }");
}

fn legacy(source: &str, expected: &str) {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let compiler = make_compiler(
        SourceVersion::Java1_4,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    )
    .expect("compiler");
    let out = compiler
        .compile_sources(&[SourceUnit::new("Main.java", source)])
        .expect("legacy compilation");
    let bytes = &out.classes["Main"];
    assert_eq!(&bytes[6..8], &[0, 48]);
    assert!(!String::from_utf8_lossy(bytes).contains("java/lang/StringBuilder"));
    assert_eq!(expected, run_verified(home, &out.classes, "Main"));
}

#[test]
fn java14_reference_class_literals() {
    legacy(
        r#"class Lazy { static { System.out.print("initialized"); } }
           class Main { public static void main(String[] a){ System.out.println(Main.class); System.out.println(Lazy.class); System.out.print(String[].class); } }"#,
        "class Main\nclass Lazy\nclass [Ljava.lang.String;",
    );
}

#[test]
fn java14_string_concatenation_and_compound_assignment() {
    legacy(
        r#"class Main { public static void main(String[] a){ String s = "n=" + a.length; s += a.length; System.out.print(s); } }"#,
        "n=00",
    );
}

#[test]
fn java14_rejects_boxing_and_unboxing() {
    let Some(compiler) = make_compiler(
        SourceVersion::Java1_4,
        None,
        ErrorFormat::Annotated,
        ColorMode::Never,
    ) else {
        return;
    };
    reject_with(
        &compiler,
        &[
            (
                "class Main { Object x = 1; }",
                "error[J0210]: incompatible types: required `java.lang.Object`, provided `int`",
            ),
            (
                "class Main { int f(Integer x){return x;} }",
                "error[J0210]: incompatible types: required `int`, provided `java.lang.Integer`",
            ),
            (
                "class Main { void f(Object x){} void g(){ f(1); } }",
                "error[J0220]: cannot apply `f(int)` to any overload",
            ),
            (
                "class Main { int f(Integer i){ return (int) i; } }",
                "error[J0200]: incompatible types: java.lang.Integer cannot be converted to int",
            ),
            (
                "class Main { int f(int[] a, Integer i){ return a[i]; } }",
                "error[J0200]: incompatible types: java.lang.Integer cannot be converted to int",
            ),
            (
                "class Main { int f(Integer i){ return i+1; } }",
                "error[J0200]: bad operand types for arithmetic operator: java.lang.Integer, int",
            ),
            (
                "class Main { Object f(boolean b, Integer i){ return b ? i : 2; } }",
                "error[J0200]: incompatible conditional operand types: java.lang.Integer, int",
            ),
        ],
    );
}

#[test]
fn varargs_position_and_trailing_dimensions() {
    reject(&[
        (
            "class Main { void f(String... args, int i) {} }",
            "error[J0002]: variable-arity parameter must be last",
        ),
        (
            "class Main { Main(int... a[]){} }",
            "error[J0002]: legacy array notation not allowed on variable-arity parameter",
        ),
        (
            "record Main(int... x, int y) {}",
            "error[J0002]: variable-arity parameter must be last",
        ),
        (
            "class Main { void f(int... a[]){} }",
            "error[J0002]: legacy array notation not allowed on variable-arity parameter",
        ),
    ]);
    accept("record Main(int x, String... args) { void f(String[]... a){} }");
}

#[test]
fn diamond_only_on_class_creation() {
    reject(&[
        (
            "class Main { java.util.List<> values; }",
            "error[J0002]: type argument expected",
        ),
        (
            "class Main { java.util.List<java.util.List<>> nested; }",
            "error[J0002]: type argument expected",
        ),
    ]);
    accept("class Main { java.util.List<String> list = new java.util.ArrayList<>(); }");
}

#[test]
fn raw_invocation_unchecked_warning() {
    let Some(cp) = shared_classpath() else { return };
    let opts = CompilerOptions::parse_javac_args(&[
        "-Xlint:unchecked",
        "-Werror",
        "--error-format=annotated",
        "--color=never",
    ])
    .expect("lint options");
    let c = Compiler::with_classpath(opts, cp);
    let result = c.compile_sources(&[SourceUnit::new(
        "Main.java",
        "class Main { void f(){ java.util.List l = new java.util.ArrayList(); l.add(1); } }",
    )]);
    assert_error(
        result,
        "error[J0400]: unchecked call to add(E) as a member of the raw type java.util.List",
    );
    c.compile_sources(&[SourceUnit::new(
        "Main.java",
        "class Main { void f(java.util.List l, java.util.List<Integer> v){ l.get(0); v.add(1); } }",
    )])
    .expect("unaffected parameter types");
}

#[test]
fn trailing_commas_in_arguments_and_formals() {
    reject(&[
        (
            "class Main { void f(){ System.out.println(1,); } }",
            "error[J0002]: argument expected",
        ),
        (
            "class Main { void f(int x,){} }",
            "error[J0002]: parameter expected",
        ),
        (
            "class Main { Main(int x,){} }",
            "error[J0002]: parameter expected",
        ),
        (
            "record Main(int x,) {}",
            "error[J0002]: record component expected",
        ),
        (
            "class Main { java.util.function.IntUnaryOperator op = (int i,) -> i; }",
            "error[J0002]: parameter expected",
        ),
    ]);
    accept("class Main { void f(){} void g(){ f(); } }");
}

#[test]
fn unnamed_parameters_exclude_methods_and_constructors() {
    reject(&[
        (
            "class Main { static void f(int _){} }",
            "error[J0002]: identifier expected",
        ),
        (
            "class Main { Main(int _){} }",
            "error[J0002]: identifier expected",
        ),
    ]);
    accept("class Main { java.util.function.IntUnaryOperator f = _ -> 1; }");
}

#[test]
fn static_methods_cannot_have_receivers() {
    reject(&[(
        "class Main { static void f(Main this){} }",
        "error[J0002]: non-static variable this cannot be referenced from a static context",
    )]);
    accept("class Main { void f(Main this){} }");
}

#[test]
fn conditional_third_operand_precedence() {
    reject(&[(
        "class Main { void f(boolean b){ int x=0; System.out.println(b ? 0 : x=1); } }",
        "error[J0200]: unexpected type: required variable, found value",
    )]);
    accept(
        "class Main { void f(boolean b){ int x=0; System.out.println(b ? 0 : (x=1)); java.util.function.IntUnaryOperator op = b ? i -> 1 : i -> 2; } }",
    );
}
