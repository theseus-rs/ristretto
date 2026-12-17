//! Parser and compile-time evaluation regressions.
use crate::harness::{assert_compiles_ok, compile_and_run_jvm, make_compiler, source_error};
use ristretto_compiler::{ColorMode, ErrorFormat, SourceUnit, SourceVersion};
use std::process::Command;

fn reject(file: &str, source: &str, message: &str) {
    let Some(c) = make_compiler(
        SourceVersion::Java25,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let rendered = source_error(c.compile_sources(&[SourceUnit::new(file, source)]));
    assert!(rendered.contains(message), "{rendered}");
}

fn run(source: &str, expected: &str) {
    if let Some(out) = compile_and_run_jvm(&[("T.java", source)], "T") {
        assert_eq!(out.trim(), expected);
    }
}

#[test]
fn inaccessible_constant_does_not_shadow_lexical_or_imported_field() {
    run(
        "import static java.lang.Integer.MAX_VALUE;
         class Base {private static final int V=2, MAX_VALUE=3;}
         class T {static final int V=1;
             static class X extends Base {static final int Y=V, Z=MAX_VALUE;}
             public static void main(String[] args){System.out.println(X.Y+\":\"+X.Z);}
         }",
        "1:2147483647",
    );
}

#[test]
fn deep_syntax_in_subprocess() {
    const CHILD: &str = "RISTRETTO_DEEP_SYNTAX_TEST";
    if let Ok(kind) = std::env::var(CHILD) {
        let source = match kind.as_str() {
            "unary" => format!("class T {{boolean b={}true;}}", "!".repeat(5000)),
            "condition" => format!(
                "class T {{boolean f(boolean b){{if({}b) return true; return false;}}}}",
                "!".repeat(500)
            ),
            "blocks" => format!(
                "class T {{void f(){}{} }}",
                "{".repeat(500),
                "}".repeat(500)
            ),
            _ => format!("class T {{void f(){}", "{".repeat(1000)),
        };
        let Some(c) = make_compiler(
            SourceVersion::Java25,
            None,
            ErrorFormat::Classic,
            ColorMode::Never,
        ) else {
            return;
        };
        let result = c.compile_sources(&[SourceUnit::new("T.java", source)]);
        if kind == "blocks" {
            result.expect("500 nested blocks are legal Java");
        } else if kind == "condition" {
            result.expect("500 unary operators in a condition are legal Java");
        } else if kind == "broken" {
            let _ = source_error(result);
        } else {
            result.expect("5000 unary operators in a field initializer");
        }
        return;
    }
    let mut failures = Vec::new();
    for kind in ["blocks", "condition", "unary", "broken"] {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "syntax_review::deep_syntax_in_subprocess",
                "--nocapture",
            ])
            .env(CHILD, kind)
            .output()
            .expect("run child");
        if !output.status.success() || !String::from_utf8_lossy(&output.stdout).contains("1 passed")
        {
            failures.push(format!(
                "{kind}: {} {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn annotated_array_dimensions_preserve_order_and_declarator() {
    run(
        r#"import java.lang.annotation.*;
        import java.lang.reflect.*;
        @Target(ElementType.TYPE_USE) @Retention(RetentionPolicy.RUNTIME) @interface A {}
        class T {
            String x @A [], plain[];
            String @A [] [] y;
            String [] @A [] z;
            public static void main(String[] args) throws Exception {
                for (String n : new String[]{"x","plain","y","z"}) {
                    AnnotatedArrayType t=(AnnotatedArrayType)T.class.getDeclaredField(n).getAnnotatedType();
                    System.out.print(t.isAnnotationPresent(A.class)+":"+t.getAnnotatedGenericComponentType().isAnnotationPresent(A.class)+" ");
                }
            }
        }"#,
        "true:false false:false true:false false:true",
    );
}

#[test]
fn array_declarator_annotation_is_resolved() {
    reject("T.java", "class T {int a @Missing [];}", "Missing");
}

#[test]
fn array_creation_annotation_is_resolved() {
    reject(
        "T.java",
        "class T {Object a=new int @Missing [1];}",
        "Missing",
    );
}

#[test]
fn grouped_local_dimension_annotation_is_resolved() {
    reject(
        "T.java",
        "class T {void f(){int a, b @Missing [];}}",
        "Missing",
    );
}

#[test]
fn grouped_loop_dimension_annotation_is_resolved() {
    reject(
        "T.java",
        "class T {void f(){for (int a @Missing []=null, b=0; b<2; b++) {}}}",
        "Missing",
    );
}

#[test]
fn text_block_java_whitespace() {
    run(
        r#"class T {public static void main(String[] a){
        String s="""
\u2003a\u2003
\u2003""";
        System.out.print(s.length()+":"+s.equals("a\n"));
    }}"#,
        "2:true",
    );
}

#[test]
fn no_declarations_after_module() {
    reject(
        "module-info.java",
        "module m {} class Lost {}",
        "end of input",
    );
}

#[test]
fn no_package_before_module() {
    reject(
        "module-info.java",
        "package p; module m {}",
        "package declarations",
    );
}

#[test]
fn yield_is_a_method_in_release_8() {
    let Some(c) = make_compiler(
        SourceVersion::Java8,
        Some(SourceVersion::Java8),
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    c.compile_sources(&[SourceUnit::new(
        "T.java",
        "class T {void yield(){} void f(){yield();}}",
    )])
    .expect("ordinary method");
}

#[test]
fn yield_prefix_increment() {
    assert_compiles_ok(&[(
        "T.java",
        "class T {int f(int x){int yield=1; yield++; return switch(x){default -> {yield ++x;}};}}",
    )]);
}

#[test]
fn yield_requires_qualified_call() {
    reject(
        "T.java",
        "class T {int yield(){return 0;} int f(){return yield();}}",
        "restricted identifier",
    );
}

#[test]
fn switch_rule_after_conditional_label() {
    assert_compiles_ok(&[(
        "T.java",
        "class T {int f(int x){final int A=1,B=2;return switch(x){case true ? A : B -> 1; default -> 2;};}}",
    )]);
}

#[test]
fn switch_rule_after_conditional_guard() {
    assert_compiles_ok(&[(
        "T.java",
        "class T {int f(Object x,boolean a,boolean b,boolean c){return switch(x){case String s when a?b:c -> 1; default -> 2;};}}",
    )]);
}

#[test]
fn primitive_class_literal_cast_operands() {
    assert_compiles_ok(&[(
        "T.java",
        "class T {Object a=(Object)int.class,b=(Object)void.class;}",
    )]);
}

#[test]
fn annotated_primitive_cast_operand() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {} class T {int x=(@A int) -1;}",
    )]);
}

#[test]
fn dependent_local_class_constants() {
    run(
        r#"class T {public static void main(String[] a){
        class X {static final int I=3; static final int Y=I+1;}
        switch(4){case X.Y: System.out.print("yes");}
    }}"#,
        "yes",
    );
}

#[test]
fn qualified_forward_constants_and_cycle() {
    run(
        r#"class T {
        static final int A=T.B+T.C, B=T.D+1, C=T.E+2, D=3, E=4;
        static final int X=T.Y, Y=T.X;
        public static void main(String[] args) {
            switch(10){case A: System.out.print("ok"+X+Y);}
        }
    }"#,
        "ok00",
    );
}

#[test]
fn array_dimension_limit() {
    let source = format!("class T {{int x{};}}", "[]".repeat(256));
    reject("T.java", &source, "too many dimensions");
    let source = format!("class T {{int[] x{};}}", "[]".repeat(255));
    reject("T.java", &source, "too many dimensions");
    let source = format!("class T {{int x{};}}", "[]".repeat(255));
    assert_compiles_ok(&[("T.java", &source)]);
}

#[test]
fn bare_case_default() {
    reject(
        "T.java",
        "class T {int f(int x){return switch(x){case default -> 1;};}}",
        "default label",
    );
}

#[test]
fn unnamed_switch_pattern() {
    reject(
        "T.java",
        "class T {int f(Object x){return switch(x){case _ -> 1;};}}",
        "underscore",
    );
}

#[test]
fn unnamed_instanceof_pattern() {
    reject(
        "T.java",
        "class T {boolean f(Object x){return x instanceof _;}}",
        "underscore",
    );
}

#[test]
fn unnamed_local_needs_initializer() {
    reject("T.java", "class T {void f(){int _;}}", "initializer");
}

#[test]
fn r2_captured_constants_shadow_fields() {
    run(
        r#"class T {static final int X=1;
            public static void main(String[] args) {
                final int X=2;
                class A {final int Y=X;}
                Object b=new Object(){final int Y=X; public String toString(){return ""+Y;}};
                System.out.print(new A().Y+":"+b);
            }}"#,
        "2:2",
    );
}

#[test]
fn r2_captured_variables_are_not_field_constants() {
    run(
        r#"class T {static final int N=1;
            public static void main(String[] a) {
                int N=a.length+2;
                class L {final int M=N; int get(){return M;}}
                System.out.print(new L().get()+":"+new L().M);
            }}"#,
        "2:2",
    );
}

#[test]
fn r2_local_constant_narrowing() {
    run(
        "class T {public static void main(String[] a) {
             final int X=2;
             class A {final int Y=X; int f(){byte b=Y;return b;}}
             System.out.println(new A().f());
         }}",
        "2",
    );
}

#[test]
fn r2_sibling_local_constants() {
    run(
        r#"class T {public static void main(String[] a) {
             class A {static final int Y=1;}
             class B {static final int Z=A.Y;}
             switch(1){case B.Z:System.out.print("ok");}
         }}"#,
        "ok",
    );
}

#[test]
fn r2_compact_nested_constants() {
    run(
        r#"class A {static final int X=1,Y=X+1;}
           void main(){switch(2){case A.Y:System.out.print("ok");}}"#,
        "ok",
    );
}

#[test]
fn r2_anonymous_nested_constants() {
    assert_compiles_ok(&[(
        "T.java",
        "class T {Object obj=new Object(){class A {static final int X=1,Y=X+1;}
          void f(){switch(2){case A.Y:break;}}};}",
    )]);
}

#[test]
fn r2_enum_body_constants() {
    assert_compiles_ok(&[(
        "T.java",
        "enum T {A {static final int X=1,Y=X+1;void f(){switch(2){case Y:break;}}}}",
    )]);
}

#[test]
fn r2_deep_productions() {
    const CHILD: &str = "RISTRETTO_DEEP_PRODUCTION_TEST";
    if let Ok(kind) = std::env::var(CHILD) {
        let source = match kind.as_str() {
            "type" => format!("class T {{ {}", "A<".repeat(15000)),
            "class" => "class T{".repeat(6000),
            _ => format!("class T {{int[] x={}", "{".repeat(25000)),
        };
        let file = ristretto_compiler::FileId(0);
        let mut bag = ristretto_compiler::DiagnosticBag::new();
        let version = SourceVersion::Java25;
        let tokens = ristretto_compiler::lexer::lex(file, &source, version, &mut bag);
        let _ = ristretto_compiler::parser::parse(file, &source, &tokens, version, &mut bag);
        assert!(bag.has_errors());
        let _ = source_error(
            make_compiler(version, None, ErrorFormat::Classic, ColorMode::Never)
                .expect("JDK")
                .compile_sources(&[SourceUnit::new("T.java", source)]),
        );
        return;
    }
    if crate::harness::openjdk_25_home().is_none() {
        return;
    }
    let mut failures = Vec::new();
    for kind in ["type", "class", "array"] {
        let out = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "syntax_review::r2_deep_productions",
                "--nocapture",
            ])
            .env(CHILD, kind)
            .output()
            .expect("run parser");
        if !out.status.success() || !String::from_utf8_lossy(&out.stdout).contains("1 passed") {
            failures.push(format!(
                "{kind}: {} {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn r2_source_boundaries() {
    let mut failures = Vec::new();
    for (since, src) in [
        (5, "@Deprecated class T {}"),
        (5, "class T {double d=0x1p0;}"),
        (8, "interface T {default void foo(){}}"),
        (8, "interface T {static void foo(){}}"),
        (8, "class T {void f(T this){}}"),
        (
            8,
            "class T {Object f(Object o){return (Cloneable & java.io.Serializable) o;}}",
        ),
        (16, "class T {void f(){enum A {X}}}"),
        (16, "class T {void f(){interface A {}}}"),
    ] {
        for level in [since - 1, since] {
            let v = SourceVersion::from_major(level).expect("version");
            let Some(c) = make_compiler(v, None, ErrorFormat::Annotated, ColorMode::Never) else {
                return;
            };
            let result = c.compile_sources(&[SourceUnit::new("T.java", src)]);
            if level == since {
                result.expect(src);
            } else if result.is_ok() || !source_error(result).contains("J0003") {
                failures.push(format!("{level}: {src}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "missing version diagnostics {failures:?}"
    );
}

#[test]
fn r2_switch_cast_label() {
    assert_compiles_ok(&[(
        "T.java",
        r#"class T {int f(String o){final String X="x";
        return switch(o){case (String) X -> 1;default -> 2;};}}"#,
    )]);
}

#[test]
fn r2_switch_cast_guard() {
    assert_compiles_ok(&[(
        "T.java",
        "class T {int f(Object o, Boolean flag){
        return switch(o){case String s when (Boolean) flag -> 1;default -> 2;};}}",
    )]);
}

#[test]
fn r2_cast_unnamed_lambda() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.util.function.*; class T {Object x=(IntConsumer) _ -> {};}",
    )]);
}

#[test]
fn r2_lambda_annotation_array() {
    assert_compiles_ok(&[(
        "T.java",
        r#"class T {java.util.function.IntConsumer f = (@SuppressWarnings({"x","y"}) int a) -> {};}"#,
    )]);
}

#[test]
fn r2_annotated_method_reference() {
    assert_compiles_ok(&[("T.java", "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A{int value();}
       class T {java.util.function.Supplier<java.util.List<String>> f = java.util.ArrayList<@A(1) String>::new;}")]);
}

#[test]
fn r2_qualified_annotated_local() {
    assert_compiles_ok(&[(
        "T.java",
        r#"import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A{}
       class T {void f(){java.lang.@A String x="";}}"#,
    )]);
}

#[test]
fn r2_annotated_record_varargs() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A{}
       record T(String @A ... args){}",
    )]);
}

#[test]
fn r2_hex_significand() {
    reject("T.java", "class T {double x=0xp1;}", "hexadecimal digit");
    reject("T.java", "class T {double x=0x.p1;}", "hexadecimal digit");
    assert_compiles_ok(&[("T.java", "class T {double x=0x.1p0,y=0x1.p0;}")]);
}

#[test]
fn r2_receiver_mismatch() {
    reject("T.java", "class T {void f(String this){}}", "receiver");
}

#[test]
fn r2_receiver_unknown() {
    reject("T.java", "class T {void f(Absent this){}}", "Absent");
}

fn runtime_annotation(target: &str, src: &str) {
    run(
        &format!(
            "import java.lang.annotation.*; @Retention(RetentionPolicy.RUNTIME)
        @Target(ElementType.{target}) @interface A {{}} {src}"
        ),
        "true",
    );
}

#[test]
fn r2_rec_ann() {
    runtime_annotation(
        "CONSTRUCTOR",
        "record T(int x) { @A T {} public static void main(String[] a){
        System.out.print(T.class.getDeclaredConstructors()[0].isAnnotationPresent(A.class));}}",
    );
}

#[test]
fn r2_con_ann() {
    runtime_annotation("TYPE_USE", "class T { @A T() {} public static void main(String[] a){
        System.out.print(T.class.getDeclaredConstructors()[0].getAnnotatedReturnType().isAnnotationPresent(A.class));}}");
}

#[test]
fn r2_recv_ann() {
    runtime_annotation(
        "TYPE_USE",
        r#"class T {void run(@A T this){} public static void main(String[] a)throws Exception {
        System.out.print(T.class.getDeclaredMethod("run").getAnnotatedReceiverType().isAnnotationPresent(A.class));}}"#,
    );
}

#[test]
fn r2_varargs_ann() {
    runtime_annotation(
        "TYPE_USE",
        r#"class T {void run(String @A ... s){} public static void main(String[] a)throws Exception {
        System.out.print(T.class.getDeclaredMethod("run",String[].class).getAnnotatedParameterTypes()[0].isAnnotationPresent(A.class));}}"#,
    );
}

#[test]
fn r2_generic_receiver_types() {
    assert_compiles_ok(&[(
        "T.java",
        "class T<X> {
        void f(T<X> this){}
        class Inner {Inner(T<X> T.this){} void g(T<X>.Inner this){}}
    }",
    )]);
    reject(
        "T.java",
        "class T<X> {void f(T<String> this){}}",
        "receiver",
    );
    reject("T.java", "class T {T(T this){}}", "receiver");
    reject(
        "T.java",
        "class T {class Inner {Inner(T Other.this){}}}",
        "receiver",
    );
}

#[test]
fn r2_record_varargs_ellipsis_target() {
    run(
        r#"import java.lang.annotation.*;
         @Target({ElementType.TYPE_USE,ElementType.FIELD,ElementType.PARAMETER})
         @Retention(RetentionPolicy.RUNTIME) @interface A {}
         record T(String @A ... args) {
             public static void main(String[] a)throws Exception {
                 var f=T.class.getDeclaredField("args");
                 var p=T.class.getDeclaredConstructors()[0].getParameters()[0];
                 System.out.print(f.getAnnotatedType().isAnnotationPresent(A.class)+":"+
                    f.isAnnotationPresent(A.class)+":"+p.getAnnotatedType().isAnnotationPresent(A.class)+":"+
                    p.isAnnotationPresent(A.class));
             }
         }"#,
        "true:false:true:false",
    );
}

#[test]
fn r2_constant_scope_boundaries() {
    run(
        r#"class T {
        static final int N=1, NEXT=T.LAST+1, LAST=3;
        static int f(int N) {class A {final int M=N;} return new A().M;}
        public static void main(String[] args) {
            {final char N=NEXT+61; class A{final String S=""+N;} System.out.print(new A().S);}
            class B {final int M=N;}
            System.out.print(":"+new B().M+":"+f(3));
        }
    }"#,
        "A:1:3",
    );
}

#[test]
fn r3_pattern_hides_field_in_captured_constants() {
    run(
        r#"class T {
            static final String X="one";
            static void after(Object o) {
                if (!(o instanceof String X)) return;
                class L {final String Y=X;}
                System.out.print(new L().Y);
            }
            public static void main(String[] a) {
                Object o="two";
                if(o instanceof String X){
                    class L {final String Y=X;}
                    System.out.print(new L().Y);
                    System.out.print(new Object(){final String Y=X; public String toString(){return Y;}});
                }
                switch(o) {
                    case String X -> {class L {final String Y=X;} System.out.print(new L().Y);}
                    default -> {}
                }
                after(o);
                class Outside {final String Y=X;}
                System.out.print(new Outside().Y);
            }
        }"#,
        "twotwotwotwoone",
    );
}

#[test]
fn r3_member_type_shadows_enclosing_local_type() {
    run(
        r#"class T {public static void main(String[] a){
            class A {static final int X=1;}
            class B {
                static class A {static final int X=2;}
                static final int Y=A.X;
                int z=A.X;
            }
            System.out.print(B.Y+":"+new B().z+":"+A.X);
        }}"#,
        "2:2:1",
    );
}

#[test]
fn r3_underscore_java8_shadow() {
    let Some(jdk) = crate::harness::openjdk_25_home() else {
        return;
    };
    let c = make_compiler(
        SourceVersion::Java8,
        Some(SourceVersion::Java8),
        ErrorFormat::Classic,
        ColorMode::Never,
    )
    .expect("compiler");
    let out = c
        .compile_sources(&[SourceUnit::new(
            "T.java",
            "class T {
        static int _=1;
        static int f(int _){return _;}
        public static void main(String[] args){
            {int _=2; System.out.print(_);}
            for(int _:new int[]{3}) System.out.print(_);
            System.out.print(f(4));
        }}",
        )])
        .expect("ordinary identifiers");
    assert_eq!(crate::harness::run_verified(jdk, &out.classes, "T"), "234");
}

#[test]
fn r3_underscore_java8_binding() {
    let Some(c) = make_compiler(
        SourceVersion::Java8,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    c.compile_sources(&[SourceUnit::new(
        "T.java",
        "class T {int f(int _){return _;} int g(){int _=2;return _;}}",
    )])
    .expect("ordinary identifiers");
}

#[test]
fn r3_underscore_java8_duplicate() {
    let Some(c) = make_compiler(
        SourceVersion::Java8,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let msg = source_error(c.compile_sources(&[SourceUnit::new(
        "T.java",
        "class T{void m(){int _=1;int _=2;}}",
    )]));
    assert!(msg.contains("already defined"), "{msg}");
}

#[test]
fn r3_nested_productions() {
    const CHILD: &str = "RISTRETTO_R3_NESTING";
    if let Ok(kind) = std::env::var(CHILD) {
        let src = match kind.as_str() {
            "annotation" => "@A(".repeat(30000),
            "array" => format!("@A({}", "{".repeat(100_000)),
            "pattern" => format!(
                "class T{{boolean f(Object x){{return x instanceof {}",
                "A(".repeat(25000)
            ),
            "conditional" => format!("class T{{int x={}", "true?1:".repeat(90000)),
            _ => format!("class T{{Object x={}class;}}", "A.".repeat(140_000)),
        };
        let file = ristretto_compiler::FileId(0);
        let mut bag = ristretto_compiler::DiagnosticBag::new();
        let version = SourceVersion::Java25;
        let tokens = ristretto_compiler::lexer::lex(file, &src, version, &mut bag);
        let _ = ristretto_compiler::parser::parse(file, &src, &tokens, version, &mut bag);
        assert_eq!(bag.has_errors(), kind != "name", "{kind}");
        return;
    }
    let mut failures = Vec::new();
    for kind in ["annotation", "array", "pattern", "conditional", "name"] {
        let out = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "syntax_review::r3_nested_productions",
                "--nocapture",
            ])
            .env(CHILD, kind)
            .output()
            .expect("run child");
        if !out.status.success() || !String::from_utf8_lossy(&out.stdout).contains("1 passed") {
            failures.push(format!(
                "{kind}: {} {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn r3_instance_constant_separate_compilation() {
    let Some(jdk) = crate::harness::openjdk_25_home() else {
        return;
    };
    let classes = assert_compiles_ok(&[("A.java", "public class A {public final int X=42;}")])
        .expect("classes");
    let dir = tempfile::tempdir().expect("class directory");
    std::fs::write(dir.path().join("A.class"), &classes["A"]).expect("A.class");
    let c = ristretto_compiler::Compiler::new(ristretto_compiler::CompilerOptions {
        java_home: Some(jdk.clone()),
        class_path: vec![dir.path().to_owned()],
        ..Default::default()
    })
    .expect("compiler");
    c.compile_sources(&[SourceUnit::new("B.java", "class B extends A {byte b=X;}")])
        .expect("constant narrowing from binary");
}

#[test]
fn r3_oversized_constant_identity() {
    let chunk = "a".repeat(32768);
    run(
        &format!(
            r#"class T {{
        static final String S="{chunk}"+"{chunk}";
        static String f(){{return S;}}
        public static void main(String[] args){{System.out.print((f()==f())+":"+(f()==f().intern()));}}
    }}"#
        ),
        "true:true",
    );
}

#[test]
fn r3_annotated_reference_receivers() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE) @interface A {}
        class T {
            java.util.function.Supplier<String> f=@A String::new;
            java.util.function.Function<String,String> g=@A String::trim;
        }",
    )]);
}

#[test]
fn r3_compact_annotated_dimensions() {
    assert_compiles_ok(&[(
        "T.java",
        "String @A [] x; @java.lang.annotation.Target(java.lang.annotation.ElementType.TYPE_USE) @interface A{} void main(){}",
    )]);
}

#[test]
fn r3_forward_constant_sum() {
    let sum = (0..128)
        .map(|i| format!("T.A{i}"))
        .collect::<Vec<_>>()
        .join("+");
    let fields = (0..128)
        .map(|i| format!("A{i}=T.BASE"))
        .collect::<Vec<_>>()
        .join(",");
    run(
        &format!(
            "class T{{static final int BASE=1,SUM={sum},{fields}; public static void main(String[] a){{System.out.print(SUM);}}}}"
        ),
        "128",
    );
}

#[test]
fn r4_pattern_constant_after_transfer() {
    run(
        r#"class T {
            static final String X="field";
            static String dispatch(Object o) {
                if (!(o instanceof String X)) switch(1) {default:return "-";}
                class L {final String Y=X;}
                return X+":"+new L().Y;
            }
            static String loop(Object o) {
                if (!(o instanceof String X)) while(true) {}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String label(Object o) {
                if (!(o instanceof String X)) exit: return "-";
                class L {final String Y=X;}
                return new L().Y;
            }
            static String reachable(Object o) {
                if (!(o instanceof String X)) while(true) {if(o==null) break;}
                class L {final String Y=X;}
                return new L().Y;
            }
            public static void main(String[] args) {
                System.out.print(dispatch("a")+":"+loop("b")+":"+label("c")+":"+reachable("d"));
            }
        }"#,
        "a:a:b:c:field",
    );
}

#[test]
fn r4_generic_method_annotation() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.lang.annotation.*;
         @Target(ElementType.METHOD) @interface M {}
         @Target(ElementType.TYPE_USE) @interface U {}
         class T {<X> @M @U X identity(X v){return v;}}",
    )]);
}

#[test]
fn r4_generic_void_method_annotation() {
    assert_compiles_ok(&[("T.java", "class T {<V> @Deprecated void m(V v){}}")]);
}

#[test]
fn r4_legal_type_arguments_and_patterns() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.util.*;
         import java.lang.annotation.*;
         @Target(ElementType.LOCAL_VARIABLE) @interface L {}
         @Target(ElementType.TYPE_USE) @interface A {}
         record R(int i) {}
         class T<X extends Comparable<X>> {
             List<?>[] xs=new List<?>[1];
             List<List<?>> x=new ArrayList<List<?>>();
             static <V> void m() {}
             void f(Object o) {
                 T.<List<?>>m();
                 if (o instanceof @L String s) {}
                 if (o instanceof R(@A var i)) {}
                 java.util.function.Consumer<String[]> c=(String @A ... a)->{};
             }
         }",
    )]);
}

macro_rules! r4_reject {
    ($name:ident, $source:expr, $message:literal) => {
        #[test]
        fn $name() {
            reject("T.java", $source, $message);
        }
    };
}

r4_reject!(
    r4_primitive_bound,
    "class T<X extends int> {}",
    "unexpected type"
);
r4_reject!(
    r4_array_bound,
    "class T {<X extends String[]> void m(){}}",
    "unexpected type"
);
r4_reject!(
    r4_creation_wildcard,
    "class T {java.util.List<?> xs=new java.util.ArrayList<?>();}",
    "wildcard"
);
r4_reject!(
    r4_method_wildcard,
    "class T {static <X> void m(){} void f(){T.<?>m();}}",
    "wildcard"
);
r4_reject!(
    r4_constructor_wildcard,
    "class T {<X> T(X x){} T t=new <?> T(1);}",
    "wildcard"
);
r4_reject!(
    r4_pattern_annotation,
    "class T {boolean f(Object o){return o instanceof @Missing String s;}}",
    "Missing"
);
r4_reject!(
    r4_pattern_switch_annotation,
    "class T {int f(Object o){return switch(o){case @Missing String x -> 1;default -> 0;};}}",
    "Missing"
);
r4_reject!(
    r4_record_component_annotation,
    "record T(int n){boolean f(Object o){return o instanceof T(@Missing var x);}}",
    "Missing"
);
r4_reject!(
    r4_pattern_target,
    "import java.lang.annotation.*; @Target(ElementType.PARAMETER) @interface A{} class T {boolean f(Object o){return o instanceof @A String s;}}",
    "not applicable"
);
r4_reject!(
    r4_record_pattern_annotation,
    "record T(int n){boolean f(Object o){return o instanceof @Deprecated T(int x);}}",
    "annotations not allowed"
);
r4_reject!(
    r4_lambda_ellipsis_annotation,
    "class T {java.util.function.Consumer<String[]> f=(String @Missing ... xs)->{};}",
    "Missing"
);
r4_reject!(
    r4_lambda_ellipsis_target,
    "class T {java.util.function.Consumer<String[]> f=(String @Deprecated ... xs)->{};}",
    "not applicable"
);
r4_reject!(
    r4_local_modifier,
    "class T {void f(){final static int i=0;}}",
    "modifier static"
);
r4_reject!(
    r4_catch_modifier,
    "class T {void f(){try{}catch(static Exception e){}}}",
    "modifier static"
);
r4_reject!(
    r4_enhanced_modifier,
    "class T {void f(int[] a){for(static int x:a){}}}",
    "modifier static"
);
r4_reject!(
    r4_resource_modifier,
    "class T {void f()throws Exception{try(static AutoCloseable c=null){}}}",
    "modifier static"
);
r4_reject!(
    r4_lambda_modifier,
    "class T {java.util.function.Consumer<String> f=(static String x)->{};}",
    "modifier static"
);
r4_reject!(
    r4_mixed_annotation_arguments,
    "@interface A{int value();int n();} @A(1,n=2) class T{}",
    "name=value"
);
r4_reject!(
    r4_trailing_annotation_comma,
    r#"@SuppressWarnings("unchecked",) class T{}"#,
    "annotation value expected"
);
r4_reject!(
    r4_compact_initializer,
    "void main(){} {System.out.print(1);}",
    "initializer"
);
r4_reject!(
    r4_compact_static_initializer,
    "static {System.out.print(1);} void main(){}",
    "initializer"
);
r4_reject!(
    r4_void_switch_selector,
    "class T{void g(){} void f(){switch(g()){default -> {}}}}",
    "'void' type not allowed"
);
r4_reject!(
    r4_void_switch_expression_selector,
    "class T{void g(){} int f(){return switch(g()){default -> 0;};}}",
    "'void' type not allowed"
);
r4_reject!(
    r4_void_conditional_then,
    r#"class T{void g(){} Object f(boolean b){return b?g():"";}}"#,
    "'void' type not allowed"
);
r4_reject!(
    r4_void_conditional_else,
    "class T{void g(){} Object f(boolean b){return b?null:g();}}",
    "'void' type not allowed"
);

#[test]
fn r4_import_semicolon_boundary() {
    let source = "import java.lang.*;; import java.util.*; class T {}";
    let Some(c) = make_compiler(
        SourceVersion::Java21,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let msg = source_error(c.compile_sources(&[SourceUnit::new("T.java", source)]));
    assert!(msg.contains("extraneous semicolon"), "{msg}");
}

#[test]
fn r4_import_semicolon_warning() {
    let Some(c) = make_compiler(
        SourceVersion::Java20,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    let out = c
        .compile_sources(&[SourceUnit::new(
            "T.java",
            "; import java.util.*; class T {}",
        )])
        .expect("warning only");
    assert!(
        out.rendered_diagnostics.contains("extraneous semicolon"),
        "{out:?}"
    );
}

#[test]
fn r4_module_duplicate_static() {
    reject(
        "module-info.java",
        "module m {requires static static java.sql;}",
        "repeated modifier",
    );
}

#[test]
fn r4_module_duplicate_transitive() {
    reject(
        "module-info.java",
        "module m {requires transitive transitive java.sql;}",
        "repeated modifier",
    );
}

#[test]
fn r4_module_empty_directive() {
    reject(
        "module-info.java",
        "module m {;}",
        "module directive expected",
    );
}

fn r4_encoding_error(encoding: &str, bytes: &[u8]) {
    let Some(cp) = crate::harness::shared_classpath() else {
        return;
    };
    let dir = tempfile::tempdir().expect("sources");
    let path = dir.path().join("T.java");
    std::fs::write(&path, bytes).expect("source");
    let c = ristretto_compiler::Compiler::with_classpath(
        ristretto_compiler::CompilerOptions {
            encoding: encoding.to_owned(),
            color_mode: ColorMode::Never,
            ..Default::default()
        },
        cp,
    );
    let msg = source_error(c.compile_paths(&[path]));
    assert!(msg.contains("T.java:3: error: unmappable"), "{msg}");
    assert!(msg.contains("// caf") && msg.contains("\n      ^"), "{msg}");
}

#[test]
fn r4_ascii_diagnostic() {
    r4_encoding_error("US-ASCII", "class T {\nint i;\n// café\n}".as_bytes());
}

#[test]
fn r4_utf8_diagnostic() {
    r4_encoding_error("UTF-8", b"\xef\xbb\xbfclass T {\r\n// abc\r\n// caf\xff\n}");
}

#[test]
fn r4_utf16_diagnostic() {
    let bytes: Vec<_> = "\u{feff}class T {\r// \u{1f600}\r// caf"
        .encode_utf16()
        .chain([0xd800])
        .flat_map(u16::to_le_bytes)
        .collect();
    r4_encoding_error("UTF-16", &bytes);
}

#[test]
fn r4_switch_call_contexts() {
    run(
        r#"class T {
            static int f(int v){return v+1;}
            static String pick(int i){return "int";}
            static String pick(Object o){return "obj";}
            public static void main(String[] a){
                int i=a.length;
                System.out.print(f(switch(i){default -> f(switch(i){default -> 1;});}));
                System.out.print(pick(switch(i){default -> 1;}));
            }
        }"#,
        "3int",
    );
}

r4_reject!(
    r4_switch_invocation_no_narrowing,
    "class T {void f(byte b){} void g(int i){f(switch(i){default -> 1;});}}",
    "no suitable method"
);

#[test]
fn r4_pattern_constant_completion_paths() {
    run(
        r#"class T {
            static final String X="field";
            static String nested(Object o) {
                if (!(o instanceof String X)) for(;;){while(true){break;}}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String doReturn(Object o) {
                if (!(o instanceof String X)) do {return "-";} while(false);
                class L {final String Y=X;}
                return new L().Y;
            }
            static String rules(Object o) {
                if (!(o instanceof String X)) switch(1){case 0 -> {return "-";} default -> {return "-";}}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String total(Object o) {
                if (!(o instanceof String X)) switch(o){case Object v -> {return "-";}}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String label(Object o) {
                outer: while (!(o instanceof String X)) return "-";
                class L {final String Y=X;}
                return new L().Y;
            }
            static String constant(Object o) {
                final boolean go=true; if (!(o instanceof String X)) while(go){}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String labeledBreak(Object o) {
                if (!(o instanceof String X)) outer: while(true){break outer;}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String switchBreak(Object o) {
                if (!(o instanceof String X)) switch(1){case 1: break; default: return "-";}
                class L {final String Y=X;}
                return new L().Y;
            }
            static String doContinue(Object o) {
                if (!(o instanceof String X)) do {continue;} while(false);
                class L {final String Y=X;}
                return new L().Y;
            }
            static String partial(Object o) {
                if (!(o instanceof String X)) switch(1){case 1: return "-";}
                class L {final String Y=X;}
                return new L().Y;
            }
            public static void main(String[] a){
                System.out.print(nested("0")+doReturn("1")+rules("2")+total("3")+label("4")
                    +constant("5")+labeledBreak("6")+switchBreak("7")+doContinue("8")+partial("9"));
            }
        }"#,
        "012345fieldfieldfieldfield",
    );
}

r4_reject!(
    r4_qualified_pattern_annotation,
    "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A{}
     class T {boolean f(Object o){return o instanceof @A java.lang.String s;}}",
    "scoping construct"
);
r4_reject!(
    r4_qualified_switch_annotation,
    "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A{}
     class T {int f(Object o){return switch(o){case @A java.lang.String x -> 1;default -> 0;};}}",
    "scoping construct"
);

#[test]
fn r4_qualified_pattern_legal() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.lang.annotation.*;
         @Target(ElementType.TYPE_USE) @interface A{}
         @Target(ElementType.LOCAL_VARIABLE) @interface L{}
         class T {boolean f(Object o){return o instanceof @L java.lang.@A String s;}}",
    )]);
}

#[test]
fn r5_unicode_escape_backslash_parity() {
    // `\u005c` produces a translated backslash that does NOT participate in further Unicode escapes.
    // `\\u000a` after `\u005c` has 1 raw `\` before `\u` (odd) -> stays in the line comment.
    let classes1 =
        assert_compiles_ok(&[("T.java", "class T {}\n// \\u005c\\\\u000a class X {}\n")]);
    if let Some(map) = classes1 {
        assert!(map.contains_key("T"));
        assert!(!map.contains_key("X"), "X should remain commented out");
    }

    // `\\\u000a` after `\u005c` has 2 raw `\` before `\u` (even) -> `\u000a` terminates the comment!
    let classes2 =
        assert_compiles_ok(&[("T.java", "class T {}\n// \\u005c\\\\\\u000a class X {}\n")]);
    if let Some(map) = classes2 {
        assert!(map.contains_key("T"));
        assert!(map.contains_key("X"), "X should be parsed on the next line");
    }
}

#[test]
fn r5_isolated_surrogates_and_sentinel_collision() {
    reject(
        "T.java",
        r#"class T { String s = "\u005cuD800"; }"#,
        "illegal escape",
    );
    reject(
        "T.java",
        r#"class T { String s = "\u005c\uD800"; }"#,
        "illegal escape",
    );
    reject(
        "T.java",
        r"class T { char c = '\u005cuD800'; }",
        "illegal escape",
    );
    reject(
        "T.java",
        r"class T { char c = '\u005c\uD800'; }",
        "illegal escape",
    );
    run(
        r#"class T {
            public static void main(String[] args) {
                String s = "\uD800";
                char c = '\uD800';
                String f = "\uFFFD";
                System.out.print(s.length() + ":" + (int) s.charAt(0) + ":" + (int) c + ":" + (int) f.charAt(0));
            }
        }"#,
        "1:55296:55296:65533",
    );
}

#[test]
fn r5_unclosed_string_and_char_stop_at_newline_after_backslash() {
    reject(
        "T.java",
        "class T { String s = \"abc\\\n; int x = 1; }",
        "unclosed string",
    );
    reject(
        "T.java",
        "class T { char c = '\\\n; int x = 1; }",
        "unclosed character",
    );
}

#[test]
fn r5_field_type_parameters_rejected() {
    reject("T.java", "class T { <U> int x; }", "type parameters");
    reject(
        "T.java",
        "class T { public <U> String s = null; }",
        "type parameters",
    );
}

#[test]
fn r5_compact_constructor_only_in_records() {
    reject("T.java", "class T { T {} }", "compact constructor");
    reject("T.java", "enum T { A; T {} }", "compact constructor");
    assert_compiles_ok(&[(
        "R.java",
        "record R(int x) { R { if (x < 0) throw new IllegalArgumentException(); } }",
    )]);
}

#[test]
fn r5_varargs_annotations_require_ellipsis() {
    reject(
        "T.java",
        "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {}
         class T { void m(int @A x) {} }",
        "'...' expected",
    );
    reject(
        "T.java",
        "import java.lang.annotation.*; @Target(ElementType.TYPE_USE) @interface A {}
         class T { java.util.function.IntUnaryOperator f = (int @A x) -> x; }",
        "'...' expected",
    );
}

#[test]
fn r5_invalid_class_this_super_receivers_rejected() {
    reject(
        "T.java",
        "class T { Object c = (String).class; }",
        "class literal",
    );
    reject(
        "T.java",
        "class T { String f() { return null; } Object c = f().class; }",
        "class literal",
    );
    reject(
        "T.java",
        "class T { T f() { return this; } Object o = f().this; }",
        "qualifier for 'this'",
    );
    reject(
        "T.java",
        "class T { T f() { return this; } String s = f().super.toString(); }",
        "qualifier for 'super'",
    );
}

#[test]
fn r5_record_identifier_allowed_in_source_15() {
    let Some(c) = make_compiler(
        SourceVersion::Java15,
        None,
        ErrorFormat::Classic,
        ColorMode::Never,
    ) else {
        return;
    };
    c.compile_sources(&[
        SourceUnit::new("record.java", "public class record {}"),
        SourceUnit::new(
            "Use.java",
            "interface I { record foo(int x); }
             class C {
                 record bar(int x) { return new record(); }
                 record baz(int x) throws Exception { return null; }
             }",
        ),
    ])
    .expect("record as type name in -source 15");
}

#[test]
fn r5_final_modifier_on_record_pattern_rejected() {
    reject(
        "T.java",
        "record Point(int x) {}
         class T { boolean f(Object o) { return o instanceof final Point(int x); } }",
        "modifiers not allowed on record patterns",
    );
}

#[test]
fn r5_inner_annotated_method_ref_and_class_literal() {
    assert_compiles_ok(&[(
        "T.java",
        "import java.lang.annotation.*;
         import java.util.function.Supplier;
         @Target(ElementType.TYPE_USE) @interface A {}
         class Outer {
             static class Inner {}
             Supplier<Inner> s = Outer.@A Inner::new;
         }",
    )]);
    reject(
        "T.java",
        "import java.lang.annotation.*;
         @Target(ElementType.TYPE_USE) @interface A {}
         class Outer { static class Inner {} Class<?> c = Outer.@A Inner.class; }",
        "error:",
    );
}

#[test]
fn r5_switch_when_guard_assignment_expression() {
    run(
        "class T {
            static boolean seen = false;
            static int check(Object o) {
                seen = false;
                int r = switch (o) {
                    case String s when seen = !s.isEmpty() -> s.length();
                    default -> 0;
                };
                return seen ? r : -1;
            }
            public static void main(String[] args) {
                System.out.print(check(\"abc\") + \":\" + check(\"\"));
            }
        }",
        "3:-1",
    );
}

#[test]
fn r5_extraneous_semicolon_before_module_rejected() {
    reject("module-info.java", "; module m {}", "extraneous semicolon");
    reject(
        "module-info.java",
        "import java.util.List; ; module m {}",
        "extraneous semicolon",
    );
}

#[test]
fn r5_non_sealed_rejects_intervening_whitespace_or_comments() {
    reject(
        "T.java",
        "sealed class Base permits Sub {}\nnon - sealed class Sub extends Base {}",
        "expected",
    );
    reject(
        "T.java",
        "sealed class Base permits Sub {}\nnon/*c*/-sealed class Sub extends Base {}",
        "expected",
    );
    assert_compiles_ok(&[(
        "T.java",
        "sealed class Base permits Sub {}\nnon-sealed class Sub extends Base {}",
    )]);
}

#[test]
fn r5_compact_source_file_starting_with_module_field() {
    assert_compiles_ok(&[(
        "Compact.java",
        "module x = new module();\nvoid main() {}\nclass module {}\n",
    )]);
}

#[test]
fn r5_grouped_local_declarator_annotated_dims_stay_on_declarator() {
    let src = "class T { void f() { int a, b @A []; } }";
    let fid = ristretto_compiler::FileId(0);
    let mut bag = ristretto_compiler::DiagnosticBag::new();
    let stream = ristretto_compiler::lexer::lex(fid, src, SourceVersion::Java25, &mut bag);
    let cu = ristretto_compiler::parser::parse(fid, src, &stream, SourceVersion::Java25, &mut bag);
    assert!(!bag.has_errors(), "{:?}", bag.items());
    let ristretto_compiler::ast::CompilationUnitKind::Ordinary(types) = &cu.kind else {
        panic!("expected ordinary unit");
    };
    let ristretto_compiler::ast::TypeDecl::Class(cls) = &types[0] else {
        panic!("expected class");
    };
    let ristretto_compiler::ast::MemberDecl::Method(m) = &cls.members[0] else {
        panic!("expected method");
    };
    let stmts = cu.arena.stmt_list(m.body.expect("body").stmts);
    let ristretto_compiler::ast::Stmt::LocalVar(lv_id, _) = cu.arena.stmt(stmts[0]) else {
        panic!("expected local var");
    };
    let decl = cu.arena.local_var(*lv_id);
    assert!(
        decl.modifiers.annotations.is_empty(),
        "grouped declarator dimension annotations must not leak into modifiers.annotations"
    );
    assert_eq!(decl.declarators.len(), 2);
    assert!(decl.declarators[0].annotated_ty.is_none());
    assert_eq!(decl.declarators[0].extra_dims, 0);
    assert!(decl.declarators[1].annotated_ty.is_some());
    assert_eq!(decl.declarators[1].extra_dims, 0);
}
