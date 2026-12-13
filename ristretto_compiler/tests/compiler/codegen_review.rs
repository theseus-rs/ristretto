//! Bytecode generation regressions checked on a verifying host JVM.
use super::{main_body, run};
use crate::harness::{assert_both_reject, assert_compiles_ok, run_differential};
use ristretto_compiler::SourceVersion;

#[test]
fn member_class_reads_capture_from_local_class() {
    main_body(
        "int x=args.length+5;
         class L { class I { int get(){return x;} } }
         System.out.print(new L().new I().get());",
        "5",
    );
}

#[test]
fn member_of_anonymous_class_captures_through_lambda() {
    main_body(
        r#"String x = "value" + args.length;
           Runnable r = new Runnable() {
               class Member { Runnable action(){return () -> System.out.print(x);} }
               public void run(){new Member().action().run();}
           };
           r.run();"#,
        "value0",
    );
}

fn super_argument(expr: &str) {
    run(
        &format!(
            "class B {{ B(Runnable r){{r.run();}} }}
         class Main {{
             int n = 5;
             class I extends B {{ I(){{ super({expr}); }} }}
             public static void main(String[] a){{ new Main().new I(); }}
         }}"
        ),
        "5",
    );
}

#[test]
fn early_lambda_captures_enclosing_instance() {
    super_argument("() -> System.out.print(n)");
}

#[test]
fn early_anonymous_captures_enclosing_instance() {
    super_argument("new Runnable(){public void run(){System.out.print(Main.this.n);}}");
}

#[test]
fn early_lambda_preserves_other_parameters_and_outer_chain() {
    run(
        "class Base { Base(java.util.function.IntUnaryOperator f){System.out.print(f.applyAsInt(2));} }
         class Main {
             int n=5;
             class Mid { int m=3; class I extends Base {
                 I(long x){super(i -> Main.this.n + m + (int)x + i);}
             }}
             public static void main(String[] a){new Main().new Mid().new I(7L);}
         }",
        "17",
    );
}

#[test]
fn record_accessors_keep_generic_method_signatures() {
    main_body(
        r#"record R<T>(T v, List<String> items){}
           System.out.print(R.class.getMethod("v").getGenericReturnType() + ":" +
               R.class.getMethod("items").getGenericReturnType());"#,
        "T:java.util.List<java.lang.String>",
    );
}

#[test]
fn qualified_super_field_uses_lexical_instance() {
    run(
        r#"class P {int n;}
         class Main extends P {
             class I extends Main {int test(){return Main.super.n++;}}
             public static void main(String[] a){
                 Main m=new Main(); m.n=7; I i=m.new I();
                 System.out.print(i.test()+":"+m.n+":"+i.n);
             }
         }"#,
        "7:8:0",
    );
}

#[test]
fn labeled_return_preserves_pattern_binding() {
    main_body(
        r#"Object o="ok";
           if (!(o instanceof String s)) stop: { return; }
           System.out.print(s);"#,
        "ok",
    );
}

#[test]
fn labeled_break_does_not_establish_a_pattern() {
    assert_both_reject(
        "labeled break",
        "Main.java",
        "class Main { String f(Object o) { if (!(o instanceof String s)) stop: { break stop; } return s; } }",
    );
}

#[test]
fn synthetic_outer_param_does_not_shadow_source_param() {
    run(
        "class Main {
            class I { I(int this$0){System.out.print(this$0);} }
            public static void main(String[] a){new Main().new I(7);}
        }",
        "7",
    );
}

#[test]
fn synthetic_capture_param_does_not_shadow_delegating_param() {
    main_body(
        "int x=args.length+3; class L {
             int f; L(int val$x){this(val$x, 0);} L(int a, int b){f=a;}
             int get(){return x*10+f;}
         }
         System.out.print(new L(7).get());",
        "37",
    );
}

#[test]
fn enum_name_parameter_is_distinct_from_source_param() {
    run(
        "enum E {A(1); int n; E(int $enum$name){n=$enum$name;} }
         class Main {public static void main(String[] a){System.out.print(E.A.n);}}",
        "1",
    );
}

fn java8_constructor_ref(member: &str) {
    let source = format!(
        "import java.util.function.IntFunction;
         class Main {{
             {member}
             void go(){{IntFunction<I> f = I::new; System.out.print(f.apply(3).n);}}
             public static void main(String[] a){{new Main().go();}}
         }}"
    );
    if let Some(result) = run_differential(
        &[("Main.java", &source)],
        "Main",
        SourceVersion::Java8,
        &["--release", "8"],
        |o| o.release = Some(SourceVersion::Java8),
    ) {
        assert_eq!(result.ristretto_stdout, "3");
    }
}

#[test]
fn private_inner_constructor_reference() {
    java8_constructor_ref("class I {int n; private I(int i){n=i;}}");
}

#[test]
fn private_varargs_constructor_reference() {
    java8_constructor_ref("static class I {int n; private I(int... i){n=i[0];}}");
}

#[test]
fn private_inner_varargs_constructor_reference() {
    java8_constructor_ref("class I {int n; private I(int... i){n=i[0];}}");
}

#[test]
fn anonymous_explicit_type_arguments_survive_erasure() {
    main_body(
        r#"System.out.print(new ArrayList<String>(){}.getClass().getGenericSuperclass()+":"+
           new java.util.function.Supplier<String>(){public String get(){return "";}}
               .getClass().getGenericInterfaces()[0]);"#,
        "java.util.ArrayList<java.lang.String>:java.util.function.Supplier<java.lang.String>",
    );
}

#[test]
fn erased_call_widens_to_object_without_casting_to_string() {
    main_body(
        "List raw=new ArrayList(); raw.add(3); List<String> list=raw;
         Object x=list.get(0); System.out.print(x);",
        "3",
    );
}

#[test]
fn erased_field_and_null_comparison_preserve_runtime_value() {
    run(
        r#"class F<T> {T t; T get(){return t;}}
         class Main {
             public static void main(String[] a){
                 F raw=new F(); raw.t=3; F<String> f=raw;
                 Object x=f.t; System.out.print(x+":"+(f.get()==null)+":"+(f.t!=null));
             }
         }"#,
        "3:false:true",
    );
}

#[test]
fn erased_values_still_cast_for_consumers() {
    main_body(
        r#"List raw=new ArrayList(); raw.add(3); List<String> list=raw;
           try {String s=list.get(0); System.out.print(s);} catch(ClassCastException e){System.out.print("s");}
           try {System.out.print(list.get(0).length());} catch(ClassCastException e){System.out.print("r");}
           List<Integer> ints=raw;
           long n=ints.get(0); System.out.print(n);"#,
        "sr3",
    );
}

#[test]
fn lambda_name_collision() {
    run(
        "class Main {
             static void lambda$main$1(){}
             public static void main(String[] a){Runnable r=()->System.out.print(1);r.run();}
         }",
        "1",
    );
}

#[test]
fn abstract_methods_count_receiver_and_wide_parameters() {
    let params = (0..127)
        .map(|i| format!("long v{i}"))
        .collect::<Vec<_>>()
        .join(",");
    for declaration in [
        "interface Main { void f",
        "abstract class Main { abstract void f",
    ] {
        let source = format!("{declaration}({params},int extra); }}");
        if let Some((classic, _)) = assert_both_reject("too many parameters", "Main.java", &source)
        {
            assert!(classic.contains("too many parameters"), "{classic}");
        }
    }
    let valid =
        format!("interface Main {{void f({params}); static void g({params},int extra){{}} }}");
    assert_compiles_ok(&[("Main.java", &valid)]);
}

#[test]
fn unqualified_super_calls_inherited_default() {
    run(
        "interface A { default int f(){return 3;} }
         class B implements A {}
         class Main extends B {
             public int f(){return 9;}
             int test(){java.util.function.IntSupplier s=()->super.f(); return super.f()+s.getAsInt();}
             public static void main(String[] a){System.out.print(new Main().test());}
         }",
        "6",
    );
}

#[test]
fn protected_super_field_uses_declaring_owner() {
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base {protected int x=5;}",
        ),
        (
            "Main.java",
            r#"class Main extends p.Base {
            int x=7;
            class Inner { int run(){return Main.super.x++;} }
            int base(){return super.x;}
            public static void main(String[] args){
                Main m=new Main();
                System.out.print(m.new Inner().run()+":"+m.base()+":"+m.x);
            }
        }"#,
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "5:6:7");
    }
}

#[test]
fn enum_switch_does_not_initialize_unrelated_enum() {
    run(
        r#"class Main {
             enum E {A}
             enum F {B; static {if(true) throw new IllegalStateException();}}
             static void unused(F f){switch(f){case B: break;}}
             public static void main(String[] a){switch(E.A){case A: System.out.print("ok");break;}}
         }"#,
        "ok",
    );
}

#[test]
fn enum_switch_evaluates_selector_before_mapping() {
    run(
        r#"class Main {
             enum E {A; static {System.out.print("init");}}
             static E get(){System.out.print("get");return null;}
             public static void main(String[] a){
                 try {switch(get()){case A: break;}}
                 catch(NullPointerException e){System.out.print("null");}
             }
         }"#,
        "getnull",
    );
}

#[test]
fn anonymous_subclass_of_enclosing_class() {
    run(
        "class Main {
            int id(){return 1;}
            Main make(){return new Main(){int id(){return Main.this.id()+1;}};}
            public static void main(String[] a){System.out.print(new Main().make().id());}
        }",
        "2",
    );
}

#[test]
fn unnamed_local_preserves_assignment_conversion() {
    main_body(
        r#"Integer i=null;
           try {int _=i;} catch(NullPointerException e){System.out.print("n");}
           List raw=new ArrayList(); raw.add(1); List<String> list=raw;
           try {String _=list.get(0);} catch(ClassCastException e){System.out.print("c");}"#,
        "nc",
    );
}

#[test]
fn initializer_can_assign_its_own_local() {
    main_body("int x=(x=3)+x; System.out.print(x);", "6");
}

#[test]
fn lambda_captures_anonymous_superclass_arguments() {
    main_body(
        "int x=args.length+5; class L{int get(){return x;}}
         Runnable r=()->System.out.print(new L(){}.get()); r.run();",
        "5",
    );
}

#[test]
fn lambda_captures_local_superclass_arguments() {
    main_body(
        "int x=args.length+5; class L{int get(){return x;}}
         Runnable r=()->{class X extends L {} System.out.print(new X().get());}; r.run();",
        "5",
    );
}

#[test]
fn member_of_local_class_forwards_constructor_captures() {
    main_body(
        "int x=args.length+5;
         class L {int get(){return x;} class M {int g(){return new L().get();}}}
         System.out.print(new L().new M().g());",
        "5",
    );
}

fn private_local_constructor(expression: &str) {
    let source = format!(
        "class Main {{
             public static void main(String[] args){{
                 int x=args.length+5;
                 class L {{private L(){{}} int get(){{return x;}}}}
                 java.util.function.Supplier<L> factory={expression};
                 System.out.print(factory.get().get());
             }}
         }}"
    );
    if let Some(result) = run_differential(
        &[("Main.java", &source)],
        "Main",
        SourceVersion::Java8,
        &["--release", "8"],
        |o| o.release = Some(SourceVersion::Java8),
    ) {
        assert_eq!(result.ristretto_stdout, "5");
    }
}

#[test]
fn private_local_constructor_bridge_includes_captures() {
    private_local_constructor("()->new L()");
}

#[test]
fn private_local_constructor_factory_includes_captures() {
    private_local_constructor("L::new");
}

#[test]
fn explicit_widening_and_instanceof_use_erased_reads() {
    main_body(
        "List raw=new ArrayList(); raw.add(42); List<String> list=raw;
           System.out.print((Object)list.get(0));
           System.out.print(list.get(0) instanceof String);",
        "42false",
    );
}

#[test]
fn legacy_accessor_avoids_user_method() {
    let source = "class Main {
        private static int value=3;
        static int access$000(){return -1;}
        static class Inner {int get(){return value;}}
        public static void main(String[] args){System.out.print(new Inner().get());}
    }";
    if let Some(classes) =
        crate::harness::assert_compiles_with_version(&[("Main.java", source)], SourceVersion::Java8)
        && let Some(home) = crate::harness::openjdk_25_home()
    {
        assert_eq!(crate::harness::run_verified(home, &classes, "Main"), "3");
    }
}

#[test]
fn lambda_local_classes_keep_lexical_enclosing_method() {
    main_body(
        "Runnable r=()->{class Local{}
             System.out.print(Local.class.getEnclosingMethod().getName());
             System.out.print(new Object(){}.getClass().getEnclosingMethod().getName());
         }; r.run();",
        "mainmain",
    );
}

#[test]
fn constructor_parameter_limit_diagnostic() {
    let params = (0..128)
        .map(|i| format!("double d{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!("class Main {{Main({params}){{}}}}");
    if let Some((classic, _)) = assert_both_reject("too many parameters", "Main.java", &source) {
        assert!(classic.contains("too many parameters"), "{classic}");
    }
}

#[test]
fn preinterned_constants_have_stable_order() {
    let items = (0..125)
        .map(|i| format!(r#""item{i}""#))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!("class Main {{String[] items={{ {items} }};}}");
    let sources = [("Main.java", source.as_str())];
    let Some(first) = assert_compiles_ok(&sources) else {
        return;
    };
    assert!(assert_compiles_ok(&sources).is_some_and(|second| second == first));
}

#[test]
fn r3_binary_qualifying_owner_after_subclass_replacement() {
    let Some(home) = crate::harness::openjdk_25_home() else {
        return;
    };
    let parent = (
        "A.java",
        "public class A {public int x=1; public static int foo(){return 2;} public int bar(){return 3;}}",
    );
    let mut classes = assert_compiles_ok(&[
        parent,
        ("B.java", "public class B extends A {}"),
        (
            "Main.java",
            r#"class Main {
            public static void main(String[] a){
                B b=new B();
                java.util.function.IntSupplier s=B::foo;
                System.out.print(b.x+":"+B.foo()+":"+b.bar()+":"+s.getAsInt());
            }
        }"#,
        ),
    ])
    .expect("compile client");
    let mut replacement = assert_compiles_ok(&[
        parent,
        (
            "B.java",
            "public class B extends A {public int x=4; public static int foo(){return 5;}}",
        ),
    ])
    .expect("compile replacement");
    classes.insert("B".into(), replacement.remove("B").expect("B.class"));
    // javac's method-reference handle still identifies the implementation A.foo.
    assert_eq!(
        crate::harness::run_verified(home, &classes, "Main"),
        "4:5:3:2"
    );
}

#[test]
fn r3_inherited_constant_preserves_receiver_without_initializing_base() {
    let sources = [
        (
            "p/B.java",
            r#"package p; class A {
            public static final int K=1; static {System.out.print("init");}
        } public class B extends A {}"#,
        ),
        (
            "Main.java",
            r#"class Main {
            static p.B get(){System.out.print("get");return null;}
            public static void main(String[] a){System.out.print(get().K);}
        }"#,
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "get1");
    }
}

#[test]
fn r3_protected_qualified_super_between_sibling_subclasses() {
    let sources = [
        (
            "p/Base.java",
            "package p; public class Base {protected int v=1;}",
        ),
        (
            "Main.java",
            "class Main extends p.Base {
            int v=2;
            class C extends p.Base {int read(){return Main.super.v++;}}
            public static void main(String[] a){Main m=new Main(); C c=m.new C();
                System.out.print(c.read()); System.out.print(c.read());}
        }",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "12");
    }
}

#[test]
fn r3_nullable_boolean_condition() {
    main_body(
        "boolean b=args.length==0; if(b?true:null) System.out.print(1);",
        "1",
    );
}

#[test]
fn r3_nullable_boolean_selected_null() {
    main_body(
        r#"try{if(args.length==0?null:true) System.out.print(1);}catch(NullPointerException e){System.out.print("n");}"#,
        "n",
    );
}

#[test]
fn r3_nullable_boolean_negated() {
    main_body("System.out.print(!(args.length==0?true:null));", "false");
}

#[test]
fn r3_prologue_local_reference_before() {
    run(
        "class Main {
        Main(int x){class L {int f(){return x;}} java.util.function.Supplier<L> s=L::new; super(); System.out.print(s.get().f());}
        public static void main(String[] a){new Main(7);}
    }",
        "7",
    );
}

#[test]
fn r3_prologue_local_reference_after() {
    run(
        "class Main {
        Main(int x){class L {int f(){return x;}} super(); java.util.function.Supplier<L> s=L::new; System.out.print(s.get().f());}
        public static void main(String[] a){new Main(7);}
    }",
        "7",
    );
}

#[test]
fn r3_prologue_local_construction() {
    run(
        "class Main {
        Main(int x){class L {int f(){return x;}} int y=new L().f(); super(); System.out.print(y);}
        public static void main(String[] a){new Main(7);}
    }",
        "7",
    );
}

#[test]
fn r3_prologue_local_outer() {
    run(
        "class Main { int i=4; class X { X(int y){class L{int f(){return i+y;}} int n=new L().f();super();System.out.print(n);}} public static void main(String[] a){new Main().new X(3);}}",
        "7",
    );
}

#[test]
fn r3_prologue_anonymous_inner_super() {
    run(
        "class Main { int i=2; class A{int m(){return i;}} class B{B(){A a=new A(){};super();System.out.print(a.m());}} public static void main(String[] a){new Main().new B();}}",
        "2",
    );
}

#[test]
fn r3_static_inner_reference_parameter() {
    assert_both_reject(
        "static inner reference parameter",
        "Main.java",
        "class Main {class I{} static java.util.function.Supplier<I> make(Main other){return I::new;}}",
    );
}

#[test]
fn r3_static_inner_reference_main() {
    assert_both_reject(
        "static inner reference main",
        "Main.java",
        "class Main {class I{} public static void main(String[] args){java.util.function.Supplier<I> s=I::new;}}",
    );
}

#[test]
fn r3_member_super_capture_implicit() {
    main_body(
        "int c=args.length+7; class L{int get(){return c;}} class M{class N extends L{}} System.out.print(new M().new N().get());",
        "7",
    );
}

#[test]
fn r3_member_super_capture_explicit() {
    main_body(
        "int c=args.length+7; class L{int get(){return c;}} class M{class N extends L{N(){super();}}} System.out.print(new M().new N().get());",
        "7",
    );
}

#[test]
fn r3_member_super_capture_anonymous() {
    main_body(
        "int c=args.length+7; class L{int get(){return c;}} System.out.print(new Object(){class N extends L{} int f(){return new N().get();}}.f());",
        "7",
    );
}

#[test]
fn r3_local_member_type_parameter() {
    main_body(
        r#"class A<X>{class B {X f(X x){return x;}}} System.out.print(new A<String>().new B().f("x"));"#,
        "x",
    );
}

#[test]
fn r3_local_member_record() {
    main_body(
        "class L{record R(int x){} R make(){return new R(1);}} System.out.print(new L().make());",
        "R[x=1]",
    );
}

#[test]
fn r3_local_member_enum() {
    main_body(
        "class L{enum E{A} Object get(){return E.A;}} System.out.print(new L().get());",
        "A",
    );
}

#[test]
fn r3_local_qualified_member() {
    main_body(
        "class L{class N{int n=1;}} L.N ref=new L().new N(); System.out.print(ref.n);",
        "1",
    );
}

#[test]
fn r3_hidden_base_instance() {
    let sources = [
        (
            "p/A.java",
            "package p; class Base {public int x=4; public static int y=5;} public class A extends Base{}",
        ),
        (
            "Main.java",
            "class Main extends p.A {int f(){return x;} public static void main(String[] a){System.out.print(new Main().f());}}",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "4");
    }
}

#[test]
fn r3_hidden_base_static() {
    let sources = [
        (
            "p/A.java",
            "package p; class Base {public int x=4; public static int y=5;} public class A extends Base{}",
        ),
        (
            "Main.java",
            "class Main extends p.A {int f(){return x;} public static void main(String[] a){System.out.print(y);}}",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "5");
    }
}

#[test]
fn r3_nearer_enclosing_field_member() {
    main_body(
        "int n=1; class A{int n=2; class B{int f(){return n;}} int g(){return new B().f();}} System.out.print(new A().g());",
        "2",
    );
}

#[test]
fn r3_nearer_enclosing_field_local() {
    main_body(
        "int n=1; class A{int n=2; int g(){class B{int f(){return n;}}return new B().f();}} System.out.print(new A().g());",
        "2",
    );
}

#[test]
fn r3_nearer_enclosing_field_anonymous() {
    main_body(
        "int n=1; class A{int n=2; int g(){return new Object(){int f(){return n;}}.f();}} System.out.print(new A().g());",
        "2",
    );
}

#[test]
fn r3_duplicate_local_type() {
    assert_both_reject(
        "duplicate local type",
        "Main.java",
        "class Main {void f(){class X{} class X{}}}",
    );
}

#[test]
fn r3_overlapping_local_types() {
    assert_both_reject(
        "overlapping local types",
        "Main.java",
        "class Main {void f(){class X{} {class X{}}}}",
    );
}

#[test]
fn r3_local_type_named_for_enclosing() {
    assert_both_reject(
        "local type named for enclosing",
        "Main.java",
        "class Main {void f(){class Main{}}}",
    );
}

#[test]
fn r3_static_local_method_capture() {
    assert_both_reject(
        "static local method capture",
        "Main.java",
        "class Main {public static void main(String[] a){int x=2;class X{static int f(){return x;}} System.out.print(X.f());}}",
    );
}

#[test]
fn r3_static_local_initializer_capture() {
    assert_both_reject(
        "static local initializer capture",
        "Main.java",
        "class Main {static int x=3;public static void main(String[] a){int x=2;class X{static int k=x;}System.out.print(X.k);}}",
    );
}

#[test]
fn r3_local_record_capture() {
    assert_both_reject(
        "local record capture",
        "Main.java",
        "class Main {public static void main(String[] a){int x=2;record R(){int f(){return x;}}System.out.print(new R().f());}}",
    );
}

#[test]
fn r3_local_interface_capture() {
    assert_both_reject(
        "local interface capture",
        "Main.java",
        "class Main {void f(){int x=2;interface X{int k=x;}}}",
    );
}

#[test]
fn r3_variant_local_member_enum_literal() {
    main_body(
        "class L {enum E {A}} System.out.print(L.E.class.getEnumConstants()[0]);",
        "A",
    );
}

#[test]
fn r3_variant_local_member_record_literal() {
    main_body(
        "class L {record R(int x){}} System.out.print(L.R.class.getRecordComponents().length);",
        "1",
    );
}

#[test]
fn r3_variant_local_member_record_constructors_and_accessors() {
    main_body(
        "class L {
            record P(int x){P{if(x==0)throw new IllegalArgumentException();}}
            record R(int x){}
            P x(){return new P(5);} R make(){return new R(6);}
        } System.out.print(new L().x()); System.out.print(new L().make().x());",
        "P[x=5]6",
    );
}

#[test]
fn r3_variant_local_member_generic_owner() {
    main_body(
        r#"class A<X>{class B{X f(X x){return x;}}}
           A<String>.B b=new A<String>().new B(); System.out.print(b.f("x"));"#,
        "x",
    );
}

#[test]
fn r3_variant_prologue_local_reference_inner() {
    run(
        "class Main {
            class X {X(int y){class L{int get(){return y;}}
                java.util.function.Supplier<L> z=L::new; super();System.out.print(z.get().get());}}
            public static void main(String[] a){new Main().new X(3);}
        }",
        "3",
    );
}

#[test]
fn r3_variant_nullable_boolean_boxed_and_short_circuit() {
    main_body(
        r#"Boolean b=true;
           try{if(args.length==0?null:b)System.out.print(1);}catch(NullPointerException ex){System.out.print("n");}
           boolean c=args.length==0;
           try{if(c&&(c?null:Boolean.FALSE))System.out.print(1);}catch(NullPointerException ex){System.out.print("n");}"#,
        "nn",
    );
}

#[test]
fn r3_variant_local_qualified_instanceof_in_lambda() {
    main_body(
        "class L{class N{}} Object other=new Object();
         java.util.function.BooleanSupplier s=()->other instanceof L.N;
         System.out.print(s.getAsBoolean());",
        "false",
    );
}

#[test]
fn r3_binary_protected_members_in_same_package() {
    let Some(home) = crate::harness::openjdk_25_home() else {
        return;
    };
    let parent = (
        "A.java",
        "class A {protected int x=1; protected static int foo(){return 2;}}",
    );
    let mut classes = assert_compiles_ok(&[
        parent,
        ("B.java", "class B extends A {}"),
        (
            "Main.java",
            "class Main {
                static class Client {static int run(B b){return 10*b.x+B.foo();}}
                public static void main(String[] a){System.out.print(Client.run(new B()));}
            }",
        ),
    ])
    .expect("compile client");
    let mut replacement = assert_compiles_ok(&[
        parent,
        (
            "B.java",
            "class B extends A {protected int x=4; protected static int foo(){return 5;}}",
        ),
    ])
    .expect("compile replacement");
    classes.insert("B".into(), replacement.remove("B").expect("B.class"));
    assert_eq!(crate::harness::run_verified(home, &classes, "Main"), "45");
}

#[test]
fn r4_enum_constructor_switch() {
    let source = "enum E {A,B; int n; E(){switch(this){case A:n=1;break;default:n=2;}}}
        class Main {public static void main(String[] a){System.out.print(E.A.n+10*E.B.n);}}";
    if let Some(diff) = run_differential(
        &[("Main.java", source)],
        "Main",
        SourceVersion::Java8,
        &["--release", "8"],
        |o| o.release = Some(SourceVersion::Java8),
    ) {
        assert_eq!(diff.ristretto_stdout, "21");
    }
}

#[test]
fn r4_enum_initializer_switch() {
    run(
        "enum E {A,B; int n=switch(this){case B->2;case A->1;};}
         class Main {public static void main(String[] a){System.out.print(E.A.n+10*E.B.n);}}",
        "21",
    );
}

fn r4_inherited_reference(body: &str) {
    let source = format!(
        "import java.util.function.*; class Main extends p.A {{
             int run(){{{body}}}
             public static void main(String[] a){{System.out.print(new Main().run());}}
         }}"
    );
    let sources = [
        (
            "p/A.java",
            "package p; class Base {public static int s(){return 1;} public final int f(){return 2;}
              protected int g(){return 3;}} public class A extends Base{}",
        ),
        ("Main.java", source.as_str()),
    ];
    run_differential(&sources, "Main", SourceVersion::Java25, &[], |_| {});
}

#[test]
fn r4_hidden_static_reference() {
    r4_inherited_reference("IntSupplier s=p.A::s;return s.getAsInt();");
}

#[test]
fn r4_hidden_final_references() {
    r4_inherited_reference(
        "IntSupplier f=new p.A()::f;ToIntFunction<p.A> g=p.A::f;return f.getAsInt()+g.applyAsInt(this);",
    );
}

#[test]
fn r4_hidden_protected_reference() {
    r4_inherited_reference("IntSupplier s=this::g;return s.getAsInt();");
}

#[test]
fn r4_expired_local_type() {
    main_body(
        r#"{class String{}}
           Object x="abc";System.out.print(x instanceof String);
           System.out.print(String[].class.getName());
           System.out.print(switch(x){case String s->s.length();default->0;});"#,
        "true[Ljava.lang.String;3",
    );
}

#[test]
fn r4_expired_local_catch_type() {
    run(
        "class X extends RuntimeException{} class Main{public static void main(String[] a){
           {class X extends RuntimeException{}}
           try{throw new X();}catch(X e){System.out.print(1);}
         }}",
        "1",
    );
}

#[test]
fn r4_inner_super_requires_initialized_outer() {
    run(
        "class Main {
            int n=7; class B extends Main {int f(){return Main.this.n;}}
            class C extends B{} class D extends B{D(){super();}}
            void check(){n=9;System.out.print(new C().f()+new D().f()+new B(){}.f());}
            public static void main(String[] a){new Main().check();}
        }",
        "27",
    );
}

fn r4_prologue_capture(before: &str, after: &str) {
    run(
        &format!(
            "class Main {{int z=4; class N {{N(int x){{
                class L {{int f(){{return z+x;}}}} {before}
                Runnable r=()->System.out.print(new L().f()); {after} r.run();
            }}}} public static void main(String[] a){{new Main().new N(3);}}}}"
        ),
        "7",
    );
}

#[test]
fn r4_prologue_local_lambda_before_super() {
    r4_prologue_capture("", "super();");
}

#[test]
fn r4_prologue_local_lambda_after_super() {
    r4_prologue_capture("super();", "");
}

#[test]
fn r4_qualified_enum_label_avoids_initialization() {
    run(
        r#"enum E{A;static{if(true)throw new RuntimeException();}}
           class Main{public static void main(String[] a){Object x="abc";
             System.out.print(switch(x){case E.A->1;case String s->s.length();default->0;});}}"#,
        "3",
    );
}

#[test]
fn r4_qualified_enum_label_removed_constant() {
    let Some(home) = crate::harness::openjdk_25_home() else {
        return;
    };
    let mut classes = assert_compiles_ok(&[
        ("E.java", "enum E{A,B}"),
        (
            "Main.java",
            "class Main{public static void main(String[] a){Object x=E.B;
          System.out.print(switch(x){case E.A->1;case E.B->2;default->0;});}}",
        ),
    ])
    .expect("compile client");
    let mut replacement =
        assert_compiles_ok(&[("E.java", "enum E{B}")]).expect("compile replacement");
    classes.insert("E".into(), replacement.remove("E").expect("E.class"));
    assert_eq!(crate::harness::run_verified(home, &classes, "Main"), "2");
}

#[test]
fn r4_protected_static_qualified_super() {
    let sources = [
        (
            "p/A.java",
            "package p;public class A{protected static int f(){return 1;}}",
        ),
        (
            "Main.java",
            "class Main extends p.A{protected static int f(){return 2;}
            class N{int g(){return Main.super.f()*10+Main.f();}}
            public static void main(String[] a){System.out.print(new Main().new N().g());}}",
        ),
    ];
    if let Some(out) = crate::harness::compile_and_run_jvm(&sources, "Main") {
        assert_eq!(out, "12");
    }
}

#[test]
fn r4_serializable_lambda_dead_branch() {
    run(
        "import java.io.*; interface Task extends Runnable,Serializable{}
         class Main{static final boolean DEBUG=false; void log(){}
            void go()throws Exception{
                Object o=new Object();
                Task t=()->{if(DEBUG){log();System.out.print(o);}else System.out.print(7);};
                new ObjectOutputStream(new ByteArrayOutputStream()).writeObject(t);t.run();
            }
            public static void main(String[] a)throws Exception{new Main().go();}}",
        "7",
    );
}

#[test]
fn r4_inherited_final() {
    assert_both_reject(
        "inherited final",
        "T.java",
        "class A{final int x=1;}class T extends A{void f(){x=2;}}",
    );
}

#[test]
fn r4_inherited_increment() {
    assert_both_reject(
        "inherited increment",
        "T.java",
        "class A{final int x=1;}class T extends A{void f(){this.x++;}}",
    );
}

#[test]
fn r4_inherited_static_final() {
    assert_both_reject(
        "inherited static final",
        "T.java",
        "class A{static final int X=1;}class B extends A{} class T{void f(){B.X=2;}}",
    );
}

#[test]
fn r4_inherited_interface_final() {
    assert_both_reject(
        "inherited interface final",
        "T.java",
        "interface A{int X=1;}class T implements A{void f(){X=2;}}",
    );
}

#[test]
fn r4_inherited_blank_final() {
    assert_both_reject(
        "inherited blank final",
        "T.java",
        "class A{final int x;A(){x=1;}}class T extends A{T(){this.x=2;}}",
    );
}

#[test]
fn r4_inherited_resource() {
    assert_both_reject(
        "inherited resource",
        "T.java",
        "class A{java.io.InputStream x;}class T extends A{void f()throws Exception{try(x){}}}",
    );
}

#[test]
fn r4_early_lambda_assignment() {
    assert_both_reject(
        "early lambda assignment",
        "T.java",
        "class T{int x;T(){Runnable r=()->{x=2;};super();r.run();}}",
    );
}

#[test]
fn r4_early_lambda_this_assignment() {
    assert_both_reject(
        "early lambda this assignment",
        "T.java",
        "class T{int x;T(){Runnable r=()->{this.x=2;};super();r.run();}}",
    );
}

#[test]
fn r4_early_qualified_initialized_field() {
    assert_both_reject(
        "early qualified initialized field",
        "T.java",
        "class T{int x=9;T(){T.this.x=2;super();}}",
    );
}

#[test]
fn r4_early_local_field() {
    assert_both_reject(
        "early local field",
        "T.java",
        "class T{int x;T(){class L{int f(){return x;}}super();}}",
    );
}

#[test]
fn r4_early_local_this() {
    assert_both_reject(
        "early local this",
        "T.java",
        "class T{int x;T(){class L{int f(){return T.this.x;}}super();}}",
    );
}

#[test]
fn r4_early_anonymous_field() {
    assert_both_reject(
        "early anonymous field",
        "T.java",
        "class T{int x;T(){Object o=new Object(){int y=x;};super();}}",
    );
}

#[test]
fn r4_early_anonymous_this() {
    assert_both_reject(
        "early anonymous this",
        "T.java",
        "class T{int x;T(){Object o=new Object(){int y=T.this.x;};super();}}",
    );
}

#[test]
fn r4_early_local_method() {
    assert_both_reject(
        "early local method",
        "T.java",
        "class T{int f(){return 3;}T(){class L{int g(){return f();}}super();}}",
    );
}

#[test]
fn r4_protected_static_host_hides_referenced_method() {
    let sources = [
        (
            "p/A.java",
            "package p;public class A{protected static int f(){return 1;}}",
        ),
        (
            "Main.java",
            "import java.util.function.IntSupplier;
          class Main extends p.A{protected static int f(){return 2;}
            class N{int g(){IntSupplier a=p.A::f,b=Main::f;return a.getAsInt()*10+b.getAsInt();}}
            public static void main(String[] a){System.out.print(new Main().new N().g());}}",
        ),
    ];
    run_differential(&sources, "Main", SourceVersion::Java25, &[], |_| {});
}

#[test]
fn r4_protected_instance_reference_on_public_superclass() {
    let sources = [
        (
            "p/A.java",
            "package p;public class A{protected int g(){return 3;}}",
        ),
        (
            "Main.java",
            "import java.util.function.*;
           class Main extends p.A {
              void test(){IntSupplier f=this::g; ToIntFunction<Main> g=Main::g;
                 System.out.print(f.getAsInt()+g.applyAsInt(this));}
              public static void main(String[] args){new Main().test();}
           }",
        ),
    ];
    run_differential(&sources, "Main", SourceVersion::Java25, &[], |_| {});
}

#[test]
fn c3_prologue_local_class_extends_enclosing_inner_and_reads_early_outer() {
    let src = r#"
        class Main {
            int g = 10;
            class GrandSup { int gv() { return g; } }
            class Mid {
                int n = 7;
                class Sup { int val() { return n; } }
                class Inner {
                    Inner() {
                        class L extends Sup {}
                        int a = new L().val();
                        class LGrand extends GrandSup {}
                        int b = new LGrand().gv();
                        Runnable r = () -> {
                            class L2 extends Sup {}
                            System.out.print(":" + new L2().val());
                        };
                        class L3 {
                            int v;
                            L3() {
                                v = Mid.this.n + Main.this.g;
                                super();
                            }
                        }
                        int c = new L3().v;
                        super();
                        System.out.print(a + ":" + b + ":" + c);
                        r.run();
                    }
                }
            }
            public static void main(String[] args) {
                new Main().new Mid().new Inner();
            }
        }
    "#;
    let Some(res) = run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert_eq!(res.ristretto_stdout, "7:10:17:7");
}

#[test]
fn c4_spill_operands_respects_reachability_after_unconditional_transfers() {
    let src = r#"
        class Main {
            static int combine(int a, int b) { return a + b; }
            static int pick(int k, boolean flag) {
                int pre = flag ? 10 : 20;
                if (k < 0) {
                    return -1;
                }
                int viaIf = switch (k) {
                    case 0 -> throw new IllegalStateException();
                    default -> pre;
                };
                return combine(viaIf, switch (k) {
                    case 1 -> {
                        int r = 0;
                        try { r = 3; } catch (Exception e) { r = -2; }
                        yield r;
                    }
                    case 2 -> {
                        try { yield 5; } finally {}
                    }
                    default -> 4;
                });
            }
            public static void main(String[] args) {
                System.out.print(pick(1, true) + ":" + pick(2, false) + ":" + pick(9, false) + ":" + pick(-1, true));
            }
        }
    "#;
    let Some(res) = run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert_eq!(res.ristretto_stdout, "13:25:24:-1");
}

#[test]
fn c5_colon_pattern_switch_local_does_not_alias_binding() {
    let src = r#"
        class Main {
            static String test(Object o) {
                switch (o) {
                    case null:
                        int x = 10;
                        return "null:" + x;
                    case Integer n when n > 0:
                        x = n + 1;
                        return "int:" + n + ":" + x;
                    case String s:
                        x = s.length();
                        return "str:" + s + ":" + x;
                    default:
                        return "other";
                }
            }
            public static void main(String[] args) {
                System.out.print(test(null) + "|" + test(5) + "|" + test("hello") + "|" + test(-1));
            }
        }
    "#;
    let Some(res) = run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert_eq!(res.ristretto_stdout, "null:10|int:5:6|str:hello:5|other");
}

#[test]
fn h5_2_grouped_local_declarator_array_annotations() {
    use ristretto_classfile::attributes::{Attribute, TargetType};
    let src = "
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE)
        @Retention(RetentionPolicy.RUNTIME)
        @interface A {}
        class Main {
            int f() {
                int a @A [] = {1, 2}, b = 3;
                return a[0] + b;
            }
        }
    ";
    let Some(classes) = assert_compiles_ok(&[("Main.java", src)]) else {
        return;
    };
    let cf = ristretto_classfile::ClassFile::from_bytes(classes["Main"].as_slice()).expect("cf");
    let method = cf
        .methods
        .iter()
        .find(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n == "f")
        })
        .expect("f");
    let mut local_targets = Vec::new();
    for attr in &method.attributes {
        if let Attribute::Code { attributes, .. } = attr {
            for ca in attributes {
                if let Attribute::RuntimeVisibleTypeAnnotations {
                    type_annotations, ..
                } = ca
                {
                    for ta in type_annotations {
                        if let TargetType::LocalVar {
                            target_type: 0x40,
                            local_variable_targets,
                        } = &ta.target_type
                        {
                            local_targets
                                .push((local_variable_targets.clone(), ta.type_path.clone()));
                        }
                    }
                }
            }
        }
    }
    assert_eq!(
        local_targets.len(),
        1,
        "only declarator `a` should carry @A, got {local_targets:?}"
    );
    assert!(
        local_targets[0].1.is_empty(),
        "@A on `a @A []` annotates the outer array dimension (empty type_path), got {:?}",
        local_targets[0].1
    );
}

#[test]
fn h29_dead_code_type_annotations_not_emitted() {
    use ristretto_classfile::attributes::{Attribute, Instruction, TargetType};
    let src = "
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE)
        @Retention(RetentionPolicy.RUNTIME)
        @interface A {}
        class Main {
            static int f(Object o, boolean live) {
                if (live) {
                    return 1;
                } else {
                    return 2;
                }
            }
            static Object g(Object o) {
                if (true) {
                    return o;
                }
                return (@A String) o;
            }
        }
    ";
    let Some(classes) = assert_compiles_ok(&[("Main.java", src)]) else {
        return;
    };
    let cf = ristretto_classfile::ClassFile::from_bytes(classes["Main"].as_slice()).expect("cf");
    let method = cf
        .methods
        .iter()
        .find(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|n| n == "g")
        })
        .expect("g");
    for attr in &method.attributes {
        if let Attribute::Code {
            code, attributes, ..
        } = attr
        {
            assert!(
                !code.iter().any(|i| matches!(i, Instruction::Checkcast(_))),
                "dead cast should be pruned"
            );
            for ca in attributes {
                if let Attribute::RuntimeVisibleTypeAnnotations {
                    type_annotations, ..
                } = ca
                {
                    assert!(
                        !type_annotations.iter().any(|ta| matches!(
                            ta.target_type,
                            TargetType::TypeArgument {
                                target_type: 0x47,
                                ..
                            } | TargetType::Offset {
                                target_type: 0x43 | 0x44,
                                ..
                            }
                        )),
                        "dead instruction type annotations must not be emitted: {type_annotations:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn h30_static_nested_in_inner_resets_type_path() {
    use ristretto_classfile::attributes::Attribute;
    let src = r#"
        import java.lang.annotation.*;
        @Target(ElementType.TYPE_USE)
        @Retention(RetentionPolicy.RUNTIME)
        @interface A {}
        class Main {
            class Inner {
                static class StaticNested {
                    class DeepInner {}
                }
                Inner.@A StaticNested f1;
                Main.Inner.@A StaticNested f2;
                Inner.StaticNested.@A DeepInner f3;
                Main.Inner.StaticNested.@A DeepInner f4;
            }
            public static void main(String[] args) {
                System.out.print("ok");
            }
        }
    "#;
    let Some(res) = run_differential(
        &[("Main.java", src)],
        "Main",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    let cf = res.ristretto_cf("Main$Inner");
    let field_paths = |fname: &str| -> Vec<Vec<u8>> {
        let field = cf
            .fields
            .iter()
            .find(|f| {
                cf.constant_pool
                    .try_get_utf8(f.name_index)
                    .is_ok_and(|n| n == fname)
            })
            .expect("field");
        let mut out = Vec::new();
        for attr in &field.attributes {
            if let Attribute::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            } = attr
            {
                for ta in type_annotations {
                    out.push(ta.type_path.iter().map(|p| p.type_path_kind).collect());
                }
            }
        }
        out
    };
    assert_eq!(field_paths("f1"), vec![Vec::<u8>::new()]);
    assert_eq!(field_paths("f2"), vec![Vec::<u8>::new()]);
    assert_eq!(field_paths("f3"), vec![vec![1u8]]);
    assert_eq!(field_paths("f4"), vec![vec![1u8]]);
}

#[test]
fn h31_pre_nestmate_private_methods_use_invokespecial() {
    use crate::harness::{openjdk_25_home, run_verified, shared_release_classpath};
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{Constant, ReferenceKind};
    use ristretto_compiler::{Compiler, CompilerOptions, SourceUnit};

    let Some(home) = openjdk_25_home() else {
        return;
    };

    // Java 8: class private instance methods across direct call, bound ref, unbound ref, and adapter ref
    let src8 = "
        import java.util.function.*;
        public class Main {
            private int priv(int x) { return x + 1; }
            private int privAdapt(int... xs) { return xs.length + 10; }
            int runAll() {
                int a = priv(1);
                IntUnaryOperator b = this::priv;
                ToIntBiFunction<Main, Integer> c = Main::priv;
                Function<Main, Integer> u = Main::privZero;
                IntSupplier d = this::privAdapt;
                return a + b.applyAsInt(2) + c.applyAsInt(this, 3) + u.apply(this) + d.getAsInt();
            }
            private Integer privZero() { return 5; }
            public static void main(String[] args) {
                System.out.print(new Main().runAll());
            }
        }
    ";
    let Some(cp8) = shared_release_classpath(SourceVersion::Java8) else {
        return;
    };
    let opts8 = CompilerOptions {
        release: Some(SourceVersion::Java8),
        source_version: SourceVersion::Java8,
        target_version: SourceVersion::Java8.default_target(),
        ..CompilerOptions::default()
    };
    let out8 = Compiler::with_classpath(opts8, cp8)
        .compile_sources(&[SourceUnit::new("Main.java", src8)])
        .expect("compile Java 8");
    let cf8 =
        ristretto_classfile::ClassFile::from_bytes(out8.classes["Main"].as_slice()).expect("cf8");
    for c in &cf8.constant_pool {
        if let Constant::MethodHandle {
            reference_kind,
            reference_index,
        } = c
            && let Ok((_, nat)) = cf8.constant_pool.try_get_method_ref(*reference_index)
            && let Ok((name_idx, _)) = cf8.constant_pool.try_get_name_and_type(*nat)
            && let Ok(name) = cf8.constant_pool.try_get_utf8(*name_idx)
            && name.to_rust_string().starts_with("priv")
        {
            assert_eq!(
                *reference_kind,
                ReferenceKind::InvokeSpecial,
                "Java 8 private method handle for {name} must use InvokeSpecial"
            );
        }
    }
    for m in &cf8.methods {
        for attr in &m.attributes {
            if let Attribute::Code { code, .. } = attr {
                for ins in code {
                    if let Instruction::Invokevirtual(idx) = ins
                        && let Ok((_, nat)) = cf8.constant_pool.try_get_method_ref(*idx)
                        && let Ok((name_idx, _)) = cf8.constant_pool.try_get_name_and_type(*nat)
                        && let Ok(name) = cf8.constant_pool.try_get_utf8(*name_idx)
                    {
                        assert!(
                            !name.to_rust_string().starts_with("priv"),
                            "Java 8 private method {name} must not use invokevirtual"
                        );
                    }
                }
            }
        }
    }
    assert_eq!(run_verified(home, &out8.classes, "Main"), "24");

    // Java 9 & 10: private interface methods across direct call, bound ref, unbound ref, and adapter ref
    let src9 = "
        import java.util.function.*;
        interface I {
            private int priv(int x) { return x + 1; }
            private Integer privZero() { return 5; }
            private int privAdapt(int... xs) { return xs.length + 10; }
            default int runAll() {
                int a = priv(1);
                IntUnaryOperator b = this::priv;
                Function<I, Integer> u = I::privZero;
                IntSupplier d = this::privAdapt;
                return a + b.applyAsInt(2) + u.apply(this) + d.getAsInt();
            }
        }
        public class Main implements I {
            public static void main(String[] args) {
                System.out.print(new Main().runAll());
            }
        }
    ";
    for ver in [SourceVersion::Java9, SourceVersion::Java10] {
        let Some(cp) = shared_release_classpath(ver) else {
            continue;
        };
        let opts = CompilerOptions {
            release: Some(ver),
            source_version: ver,
            target_version: ver.default_target(),
            ..CompilerOptions::default()
        };
        let out = Compiler::with_classpath(opts, cp)
            .compile_sources(&[SourceUnit::new("Main.java", src9)])
            .expect("compile Java 9/10");
        let cf =
            ristretto_classfile::ClassFile::from_bytes(out.classes["I"].as_slice()).expect("cf");
        for c in &cf.constant_pool {
            if let Constant::MethodHandle {
                reference_kind,
                reference_index,
            } = c
                && let Ok((_, nat)) = cf
                    .constant_pool
                    .try_get_interface_method_ref(*reference_index)
                && let Ok((name_idx, _)) = cf.constant_pool.try_get_name_and_type(*nat)
                && let Ok(name) = cf.constant_pool.try_get_utf8(*name_idx)
                && name.to_rust_string().starts_with("priv")
            {
                assert_eq!(
                    *reference_kind,
                    ReferenceKind::InvokeSpecial,
                    "{ver:?} private interface method handle for {name} must use InvokeSpecial"
                );
            }
        }
        for m in &cf.methods {
            for attr in &m.attributes {
                if let Attribute::Code { code, .. } = attr {
                    for ins in code {
                        if let Instruction::Invokeinterface(idx, _) = ins
                            && let Ok((_, nat)) =
                                cf.constant_pool.try_get_interface_method_ref(*idx)
                            && let Ok((name_idx, _)) = cf.constant_pool.try_get_name_and_type(*nat)
                            && let Ok(name) = cf.constant_pool.try_get_utf8(*name_idx)
                        {
                            assert!(
                                !name.to_rust_string().starts_with("priv"),
                                "{ver:?} private interface method {name} must not use invokeinterface"
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(run_verified(home, &out.classes, "Main"), "20");
    }
}

#[test]
fn h32_local_class_ctor_parameter_annotations_aligned() {
    let src = r#"
        import java.lang.annotation.*;
        import java.lang.reflect.*;
        @Retention(RetentionPolicy.RUNTIME)
        @interface A {}
        class Main {
            void instanceMethod(int cap) {
                class LocalInstNoCap {
                    LocalInstNoCap(@A int x) {}
                }
                class LocalInstWithCap {
                    LocalInstWithCap(@A int x, int y) { int z = cap + x + y; }
                }
                check(LocalInstNoCap.class);
                check(LocalInstWithCap.class);
            }
            static void staticMethod(int cap) {
                class LocalStaticWithCap {
                    LocalStaticWithCap(@A int x) { int z = cap + x; }
                }
                check(LocalStaticWithCap.class);
            }
            static void check(Class<?> c) {
                Constructor<?> ctor = c.getDeclaredConstructors()[0];
                Annotation[][] pas = ctor.getParameterAnnotations();
                Parameter[] ps = ctor.getParameters();
                System.out.print(ctor.getParameterCount() == pas.length);
                System.out.print(":");
                for (int i = 0; i < ps.length; i++) {
                    System.out.print(ps[i].getAnnotations().length);
                }
                System.out.print("|");
            }
            public static void main(String[] args) {
                new Main().instanceMethod(42);
                staticMethod(42);
            }
        }
    "#;
    // OpenJDK javac itself triggers AIOOBE on local class constructors with captures;
    // verify Ristretto's aligned output directly on the host verifying JVM.
    run(src, "true:01|true:0010|true:01|");
}

#[test]
fn h33_jni_header_intersection_and_cpp_escaping() {
    use crate::harness::{openjdk_25_home, shared_classpath};
    use ristretto_compiler::{Compiler, CompilerOptions};

    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let src_dir = tmp.path().join("src").join("pkg_a");
    let out_dir = tmp.path().join("out");
    let hdr_dir = tmp.path().join("hdr");
    std::fs::create_dir_all(&src_dir).expect("mkdir");

    let f_main = src_dir.join("My$Class.java");
    std::fs::write(
        &f_main,
        r"
package pkg_a;
import java.io.Serializable;
import java.lang.annotation.Native;

public class My$Class<T extends RuntimeException & Serializable, U extends Serializable & Cloneable> {
    @Native public static final int A$B = 1;
    @Native public static final int CAF\u00e9 = 2;
    public native void m(T t, U u);
    public static class Inner {
        @Native public static final int TAG = 7;
        @Native public static final int X$Y = 8;
        public native void f();
    }
}
",
    )
    .expect("write My$Class.java");

    let f_cafe = src_dir.join("Caf\u{00e9}.java");
    std::fs::write(
        &f_cafe,
        r"
package pkg_a;
import java.lang.annotation.Native;

public class Caf\u00e9 {
    @Native public static final int VAL\u00e9 = 5;
    public native void g();
}
",
    )
    .expect("write Cafe.java");

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(out_dir),
        header_output_dir: Some(hdr_dir.clone()),
        source_files: vec![f_main, f_cafe],
        ..CompilerOptions::default()
    };
    Compiler::with_classpath(opts, cp)
        .compile_files()
        .expect("compile -h");

    let h_main = std::fs::read_to_string(hdr_dir.join("pkg_a_My_Class.h")).expect("main header");
    assert!(h_main.contains("#ifndef _Included_pkg_a_My_00024Class"));
    assert!(h_main.contains("#define pkg_a_My_00024Class_A_00024B 1L"));
    assert!(h_main.contains("#define pkg_a_My_00024Class_CAF_000e9 2L"));
    assert!(
        h_main.contains("(JNIEnv *, jobject, jthrowable, jobject);"),
        "intersection first bound RuntimeException must map to jthrowable:\n{h_main}"
    );
    assert!(!h_main.contains("#define pkg_a_My$"));

    let h_inner =
        std::fs::read_to_string(hdr_dir.join("pkg_a_My_Class_Inner.h")).expect("inner header");
    assert!(h_inner.contains("#ifndef _Included_pkg_a_My_00024Class_Inner"));
    assert!(h_inner.contains("#define pkg_a_My_00024Class_Inner_TAG 7L"));
    assert!(h_inner.contains("#define pkg_a_My_00024Class_Inner_X_00024Y 8L"));

    let h_cafe = std::fs::read_to_string(hdr_dir.join("pkg_a_Caf\u{00e9}.h")).expect("cafe header");
    assert!(h_cafe.contains("#ifndef _Included_pkg_a_Caf_000e9"));
    assert!(h_cafe.contains("/* Header for class pkg_a_Caf_000e9 */"));
    assert!(h_cafe.contains(" * Class:     pkg_a_Caf_000e9"));
    assert!(h_cafe.contains("#define pkg_a_Caf_000e9_VAL_000e9 5L"));
}
