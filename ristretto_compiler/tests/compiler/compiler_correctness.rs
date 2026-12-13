//! Compiler correctness regressions covering resolution, typing and class-file emission.
use super::{main_body, run};
use crate::harness::{
    assert_both_reject, assert_both_reject_multi, assert_compiles_ok, assert_compiles_with_version,
    openjdk_25_home, run_verified, run_verified_with_args,
};
use ristretto_compiler::SourceVersion;

#[test]
fn nonconstant_field_shadows_outer_constant() {
    run(
        "class Main {
        static final int X=1;
        static class S { static int X=2; static final int Y=X; }
        public static void main(String[] args){ System.out.print(S.Y); }
    }",
        "2",
    );
}

#[test]
fn mutable_field_shadows_statically_imported_constant() {
    run(
        "import static java.lang.Integer.MAX_VALUE;
         class Main {
             static int MAX_VALUE=5;
             static final int Y=MAX_VALUE;
             public static void main(String[] args){ System.out.print(Y); }
         }",
        "5",
    );
}

#[test]
fn field_shadows_type_in_qualified_constant() {
    run(
        "class Main {
        static class X { static final int v=1; }
        static class C { static final int v=2; }
        static C X=new C();
        static final int Y=X.v;
        public static void main(String[] args){ System.out.print(Y); }
    }",
        "2",
    );
}

#[test]
fn long_constant_dependency_chain() {
    run(
        "class Main {
        static final int A=1,B=A+1,C=B+1,D=C+1,E=D+1,F=E+1,G=F+1,H=G+1,I=H+1;
        public static void main(String[] args){ switch(9){case I: System.out.print(I);} }
    }",
        "9",
    );
}

#[test]
fn string_identity_cast_preserves_interning() {
    main_body(r#"System.out.print(("a" + (String)"b")=="ab");"#, "true");
}

#[test]
fn finally_break_uses_lexical_target() {
    main_body(
        r#"
        while(true) {
            try {
                switch(args.length) { case 0: return; }
                System.out.print("bad");
            } finally { break; }
        }
        System.out.print("ok");
    "#,
        "ok",
    );
}

#[test]
fn finally_continue_uses_lexical_target() {
    main_body(
        r#"
        for(int i=0; i<2; i++){
            try {
                for(int j=0;j<1;j++) { return; }
                System.out.print("bad");
            } finally { System.out.print(i); continue; }
        }
    "#,
        "01",
    );
}

#[test]
fn local_class_forwards_captured_declaration() {
    main_body(
        "int n=5; class A {int a(){return n;}}
        class B {int b(int n){return new A().a();}}
        System.out.print(new B().b(7));",
        "5",
    );
}

#[test]
fn local_class_capture_shadowed_by_incompatible_parameter() {
    main_body(
        r#"int n=5; class A {int a(){return n;}}
        class B {int b(String n){return new A().a();}}
        System.out.print(new B().b("shadow"));"#,
        "5",
    );
}

#[test]
fn capture_forwarding_through_lambda_and_nested_local_class() {
    main_body(
        "int n=5; class A {int a(){return n;}}
        class B {int b(int n){
            class C {int c(){return new A().a() + n;}}
            java.util.function.IntSupplier read=()->new A().a() + new C().c();
            return read.getAsInt();
        }}
        System.out.print(new B().b(7));",
        "17",
    );
}

#[test]
fn standalone_switch_promotes_all_results_including_yields() {
    main_body(
        "Integer x=2;
        var a=switch(args.length){case 0 -> x; default -> 1.5;};
        var b=switch(args.length){case 0 -> {yield x;} case 1 -> 3L; default -> 1.5;};
        System.out.println(a); System.out.print(b);",
        "2.0\n2.0",
    );
}

#[test]
fn standalone_switch_unboxes_only_mixed_arms() {
    main_body(
        r#"Integer x=null;
        var same=switch(args.length){case 0 -> x; default -> Integer.valueOf(3);};
        System.out.print(same);
        try {
            var mixed=switch(args.length){case 0 -> x; default -> 1;};
            System.out.print(mixed);
        } catch (NullPointerException e){System.out.print(" unboxed");}"#,
        "null unboxed",
    );
}

#[test]
fn standalone_switch_narrows_representable_constants() {
    main_body(
        "byte b=2;
        var x=switch(args.length){case 0 -> b; case 1 -> 1; default -> {yield 127;}};
        Byte y=x; System.out.print(y);",
        "2",
    );
}

#[test]
fn standalone_switch_unboxes_booleans_and_checks_every_narrowing() {
    main_body(
        r#"byte b=1;
        var wide=switch(args.length){case 0 -> b; case 1 -> 42; default -> 128;};
        Integer i=wide;
        System.out.print(i);
        Boolean flag=null;
        try {
            var f=switch(args.length){case 0 -> flag; default -> false;};
            System.out.print(f);
        } catch (NullPointerException e){System.out.print(" unboxed");}"#,
        "1 unboxed",
    );
}

#[test]
fn switch_pattern_requires_checked_conversion() {
    for source in [
        "class Main { String f(Object o){ return switch(o){case java.util.List<String> s -> s.get(0); default -> null;}; }}",
        "class Main { int f(String o){ return switch(o){case Integer i -> i; default -> 0;}; }}",
    ] {
        assert_both_reject("incompatible pattern", "Main.java", source);
    }
    assert_compiles_ok(&[(
        "Main.java",
        "import java.util.*;
         class Main {
             int f(Object o){return switch(o){case List<?> s -> s.size(); default -> 0;};}
             int g(Collection<String> c){return switch(c){case List<String> s -> s.size(); default -> 0;};}
             int h(ArrayList<String> c){return switch(c){case List<String> s -> s.size();};}
         }",
    )]);
}

#[test]
fn record_pattern_requires_record_and_exact_arity_at_each_level() {
    for pat in [
        "R(int x)",
        "String()",
        "Box(R(int x))",
        "Box(String())",
        "R(int x,int y,int z)",
    ] {
        let source = format!(
            "record R(int x,int y) {{}} record Box(Object o) {{}}
             class Main {{ int f(Object o) {{return switch(o){{ case {pat} -> 1; default -> 0; }};}} }}"
        );
        assert_both_reject(pat, "Main.java", &source);
    }
    assert_both_reject(
        "nested instanceof",
        "Main.java",
        "record Box(Object o) {} class Main { boolean f(Object o) {return o instanceof Box(String());}}",
    );
}

#[test]
fn switch_constants_require_compatible_selector() {
    for label in ["1", r#""x""#] {
        if let Some((_, annotated)) = assert_both_reject(
            label,
            "Main.java",
            &format!(
                "class Main {{ void f(Object o){{switch(o){{case {label}:break;default:break;}}}} }}"
            ),
        ) {
            assert!(annotated.contains("J0200"), "{annotated}");
        }
    }
    assert_compiles_ok(&[(
        "Main.java",
        "class Main {void f(Byte b){switch(b){case 1: break;}}}",
    )]);
}

#[test]
fn switch_requires_result_even_with_contextual_type() {
    for ty in ["int", "var"] {
        assert_both_reject(
            "missing result",
            "Main.java",
            &format!(
                "class Main {{void f(int n){{ {ty} x=switch(n){{default -> throw new IllegalStateException();}};}}}}"
            ),
        );
    }
}

#[test]
fn switch_guard_cannot_be_constant_false() {
    for guard in ["false", "1+1==3"] {
        assert_both_reject(
            "false guard",
            "Main.java",
            &format!(
                "class Main {{ int f(Object o){{return switch(o){{case String s when {guard} -> 1; default -> 0;}};}} }}"
            ),
        );
    }
}

fn version_boundary(src: &str, before: SourceVersion, since: SourceVersion) {
    let sources = &[("Main.java", src)];
    if let Some((_, annotated)) = assert_both_reject_multi(src, sources, before, Some(before)) {
        assert!(annotated.contains("J0003"), "{annotated}");
    }
    assert_compiles_with_version(sources, since);
}

#[test]
fn private_interface_methods_require_java9() {
    for modifier in ["", "static"] {
        version_boundary(
            &format!(
                "interface Main {{ private {modifier} int f(){{return 1;}} default int g(){{return f();}} }}"
            ),
            SourceVersion::Java8,
            SourceVersion::Java9,
        );
    }
}

#[test]
fn comma_case_labels_require_java14() {
    version_boundary(
        "class Main {void f(int n){switch(n){case 0,1:break;}}}",
        SourceVersion::Java8,
        SourceVersion::Java14,
    );
}

#[test]
fn enhanced_selector_requires_pattern_switch_support() {
    version_boundary(
        "class Main {void f(Object o){switch(o){default:break;}}}",
        SourceVersion::Java8,
        SourceVersion::Java21,
    );
    version_boundary(
        "enum E {A} class Main {void f(E e){switch(e){case E.A:break;}}}",
        SourceVersion::Java17,
        SourceVersion::Java21,
    );
}

#[test]
fn inner_class_static_members_require_java16_except_constants() {
    for member in [
        "static int i=1;",
        "static final Integer i=1;",
        "static void m(){}",
        "static {}",
        "static class N {}",
    ] {
        version_boundary(
            &format!("class Main {{ class Inner {{ {member} }} }}"),
            SourceVersion::Java8,
            SourceVersion::Java16,
        );
    }
    assert_compiles_with_version(
        &[(
            "Main.java",
            r#"class Main {
        class Inner { static final int K=1+2; static final String S="x"+K; }
        static class Nested { static int i; }
    }"#,
        )],
        SourceVersion::Java8,
    );
}

#[test]
fn nest_host_with_dollar_in_top_level_name() {
    run(
        "class Outer$Impl { private int x=42;
         class Inner { class Deep {int get(){return x;}} }
         int read(){return new Inner().new Deep().get();} }
         class Main {public static void main(String[] a){System.out.print(new Outer$Impl().read());}}",
        "42",
    );
}

#[test]
fn anonymous_signature_can_name_private_nest_member() {
    run(
        "class Main {
        private static class Token {}
        private static class Base { int read(Main.Token t){return 42;} }
        public static void main(String[] args) {
            Base b = new Base(){ int read(Main.Token t){ return super.read(t); } };
            System.out.print(b.read(new Token()));
        }
    }",
        "42",
    );
}

#[test]
fn dollar_prefix_does_not_grant_private_access() {
    assert_both_reject(
        "separate nests",
        "Main.java",
        "class Main {private static int value;} class Main$Other {int n=Main.value;}",
    );
}

#[test]
fn enum_argument_assertion_obeys_vm_setting() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let classes = assert_compiles_ok(&[(
        "Main.java",
        r#"
        enum E { A(()->{assert false;}); final Runnable r; E(Runnable r){this.r=r;} }
        class Main {public static void main(String[] args){
            try { E.A.r.run(); System.out.print("disabled"); }
            catch(AssertionError e){ System.out.print("enabled"); }
        }}"#,
    )])
    .expect("enum");
    assert_eq!(run_verified(home, &classes, "Main"), "disabled");
    assert_eq!(
        run_verified_with_args(home, &classes, "Main", &["-ea"]),
        "enabled"
    );
}

#[test]
fn enum_values_field_collision() {
    run("enum Main { A,B; private static final Main[] $VALUES={B}, $VALUES$={A};
        public static void main(String[] args){
            System.out.print(values().length); System.out.print($VALUES[0]); System.out.print($VALUES$[0]);
        }}", "2BA");
}

#[test]
fn implicitly_sealed_enum_permits_constant_bodies() {
    run(
        "enum E { A {}, B, C {} } enum Plain {A}
        class Main {public static void main(String[] args) {
            System.out.print(E.class.isSealed());
            System.out.print(E.class.getPermittedSubclasses().length);
            System.out.print(Plain.class.isSealed());
        }}",
        "true2false",
    );
}

#[test]
fn primitive_array_lub_retains_both_marker_interfaces() {
    main_body(
        "var a=args.length==0 ? new int[]{1} : new byte[]{2};
        java.io.Serializable s=a; Cloneable c=a; System.out.print(s==c);",
        "true",
    );
}

#[test]
fn null_type_cannot_be_cast_directly_to_primitive() {
    for ty in ["int", "boolean", "double"] {
        assert_both_reject(
            ty,
            "Main.java",
            &format!("class Main {{ {ty} i=({ty})null; }}"),
        );
    }
    assert_compiles_ok(&[(
        "Main.java",
        "class Main { int f(Integer x){return (int)x;} int g(){return (int)(Integer)null;} }",
    )]);
}
