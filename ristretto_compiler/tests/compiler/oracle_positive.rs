//! Layer 1 differential oracle tests: positive compilation, bytecode verification, runtime
//! execution parity against host `OpenJDK` 25 `javac` + `java -Xverify:all`, and ABI/metadata
//! checks.

use crate::harness::{openjdk_25_home, run_differential, shared_classpath};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, ClassFile};
use ristretto_compiler::{
    Compiler, CompilerOptions, DebugInfo, SourceUnit, SourceVersion, TargetVersion,
};

#[test]
fn oracle_hello_world_and_target_bytecode_versions() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let src = r#"public class HelloWorld {
    public static void main(String[] args) {
        System.out.println("Hello, World!");
    }
}
"#;
    // Verify --release across all modern LTS versions via pure-Rust ct.sym against OpenJDK javac.
    for (release_str, ver, expected_major) in [
        ("8", SourceVersion::Java8, 52u16),
        ("11", SourceVersion::Java11, 55u16),
        ("17", SourceVersion::Java17, 61u16),
        ("21", SourceVersion::Java21, 65u16),
        ("25", SourceVersion::Java25, 69u16),
    ] {
        let Some(res) = run_differential(
            &[("HelloWorld.java", src)],
            "HelloWorld",
            ver,
            &["--release", release_str],
            |opts| {
                opts.release = Some(ver);
            },
        ) else {
            return;
        };
        assert_eq!(res.ristretto_stdout.trim(), "Hello, World!");
        let r_cf = res.ristretto_cf("HelloWorld");
        let j_cf = res.openjdk_cf("HelloWorld");
        assert_eq!(r_cf.version.major(), expected_major);
        assert_eq!(r_cf.version.major(), j_cf.version.major());
    }

    // Verify legacy Java 1.4 / 5 / 6 / 7 classfile major versions & verification.
    for (ver, expected_major) in [
        (SourceVersion::Java1_4, 48u16),
        (SourceVersion::Java5, 49u16),
        (SourceVersion::Java6, 50u16),
        (SourceVersion::Java7, 51u16),
    ] {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: ver,
            target_version: TargetVersion(ver),
            ..CompilerOptions::default()
        };
        let compiler = Compiler::with_classpath(opts, cp.clone());
        let out = compiler
            .compile_sources(&[SourceUnit::new("HelloWorld.java", src)])
            .expect("legacy compile");
        let cf = ClassFile::from_bytes(out.classes["HelloWorld"].as_slice()).expect("parse");
        cf.verify().expect("verify legacy class");
        assert_eq!(cf.version.major(), expected_major);
    }
}

#[test]
fn oracle_language_basics_control_flow_and_exceptions() {
    let src = r#"import java.util.List;

public class ControlFlow {
    static class Resource implements AutoCloseable {
        final String name;
        final boolean failClose;
        Resource(String name, boolean failClose) {
            this.name = name;
            this.failClose = failClose;
        }
        @Override
        public void close() {
            System.out.println("close:" + name);
            if (failClose) {
                throw new IllegalStateException("close-err:" + name);
            }
        }
    }

    public static void main(String[] args) {
        int x = 10;
        int y = ++x + x++ + (x << 2) - (x >>> 1);
        short s = (y > 0) ? (short) 7 : 0;
        long bits = (1L << 40) | 0xFFL;
        System.out.println("math=" + y + "," + s + "," + bits);

        int sum = 0;
        outer:
        for (int i = 0; i < 4; i++) {
            for (int j = 0; j < 4; j++) {
                if (j == 2) continue outer;
                if (i == 3 && j == 1) break outer;
                sum += i * 10 + j;
            }
        }
        System.out.println("loop=" + sum);

        int[] arr = {2, 4, 6};
        int arrSum = 0;
        for (int v : arr) arrSum += v;
        StringBuilder sb = new StringBuilder();
        for (String item : List.of("a", "b", "c")) sb.append(item);
        System.out.println("foreach=" + arrSum + ":" + sb);

        StringBuilder sw = new StringBuilder();
        for (int k = 0; k < 4; k++) {
            switch (k) {
                case 0:
                case 1:
                    sw.append("low;");
                    break;
                case 2:
                    sw.append("two;");
                default:
                    sw.append("def;");
            }
        }
        String tag = "beta";
        switch (tag) {
            case "alpha": sw.append("A"); break;
            case "beta": sw.append("B"); break;
            default: sw.append("Z");
        }
        System.out.println("switch=" + sw);

        try (Resource r1 = new Resource("r1", true); Resource r2 = new Resource("r2", false)) {
            throw new IllegalArgumentException("body");
        } catch (IllegalArgumentException | IllegalStateException ex) {
            System.out.println("caught=" + ex.getMessage() + ",suppressed=" + ex.getSuppressed().length);
            if (ex.getSuppressed().length > 0) {
                System.out.println("sup0=" + ex.getSuppressed()[0].getMessage());
            }
        } finally {
            System.out.println("finally-ok");
        }
    }
}
"#;
    let _ = run_differential(
        &[("ControlFlow.java", src)],
        "ControlFlow",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn oracle_oop_inner_anonymous_local_and_enums() {
    let src = r##"public class OopOracle {
    interface Greeter {
        String greet();
        default String shout() { return greet().toUpperCase(); }
        static String tag() { return "GREETER"; }
    }

    static class Base {
        final String label;
        Base(String label) { this.label = label; }
        Object copy() { return label; }
    }

    static class Sub extends Base {
        Sub(String label) { super("sub:" + label); }
        @Override
        String copy() { return label + "!"; }
    }

    enum Op {
        ADD {
            @Override
            int apply(int a, int b) { return a + b; }
        },
        MUL {
            @Override
            int apply(int a, int b) { return a * b; }
        };
        abstract int apply(int a, int b);
    }

    private final String ownerName;
    OopOracle(String ownerName) { this.ownerName = ownerName; }

    class Inner {
        private final int level;
        Inner(int level) { this.level = level; }
        String describe() { return OopOracle.this.ownerName + "#" + level; }
    }

    Greeter makeAnon(final String suffix, int count) {
        class LocalHelper {
            String format() { return ownerName + "/" + suffix + "/" + count; }
        }
        LocalHelper helper = new LocalHelper();
        return new Greeter() {
            @Override
            public String greet() { return helper.format(); }
        };
    }

    public static void main(String[] args) {
        Base b = new Sub("hi");
        System.out.println("bridge=" + b.copy());
        System.out.println("enum=" + Op.ADD.apply(3, 4) + "," + Op.MUL.apply(3, 4));
        OopOracle o = new OopOracle("root");
        Inner inner = o.new Inner(7);
        System.out.println("inner=" + inner.describe());
        Greeter g = o.makeAnon("tail", 9);
        System.out.println("anon=" + g.greet() + "," + g.shout() + "," + Greeter.tag());
    }
}
"##;
    let Some(res) = run_differential(
        &[("OopOracle.java", src)],
        "OopOracle",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };

    let outer = res.ristretto_cf("OopOracle");
    assert!(
        outer
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::NestMembers { .. })),
        "outer class should emit NestMembers"
    );
    assert!(
        outer
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::InnerClasses { .. })),
        "outer class should emit InnerClasses"
    );
    let inner = res.ristretto_cf("OopOracle$Inner");
    assert!(
        inner
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::NestHost { .. })),
        "inner class should emit NestHost"
    );
}

#[test]
fn oracle_generics_lambdas_method_refs_and_varargs() {
    let src = r#"import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.function.Function;
import java.util.function.IntFunction;
import java.util.stream.Collectors;

public class GenericsLambdas {
    static class Box<T> {
        private final T value;
        Box(T value) { this.value = value; }
        T get() { return value; }
        <R> Box<R> map(Function<? super T, ? extends R> fn) {
            return new Box<>(fn.apply(value));
        }
    }

    static String join(String sep, String... parts) {
        return String.join(sep, parts);
    }

    public static void main(String[] args) {
        var box = new Box<>("ristretto");
        var len = box.map(String::length).get();
        System.out.println("box=" + len);

        var drinks = List.of("Espresso", "Ristretto", "Cappuccino", "Latte");
        var filtered = drinks.stream()
            .filter(d -> d.length() > 6)
            .map(String::toUpperCase)
            .collect(Collectors.toList());
        System.out.println("stream=" + filtered);

        IntFunction<String[]> arrayCtor = String[]::new;
        String[] arr = arrayCtor.apply(2);
        arr[0] = "x";
        arr[1] = "y";
        System.out.println("arrCtor=" + Arrays.toString(arr));

        List<Integer> nums = new ArrayList<>(List.of(1, 2, 3));
        System.out.println("diamond=" + nums);
        System.out.println("varargs0=" + join("-"));
        System.out.println("varargs2=" + join("-", "a", "b"));
    }
}
"#;
    let Some(res) = run_differential(
        &[("GenericsLambdas.java", src)],
        "GenericsLambdas",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };

    let box_cf = res.ristretto_cf("GenericsLambdas$Box");
    assert!(
        box_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::Signature { .. })),
        "generic class Box<T> must emit Signature attribute"
    );
    let main_cf = res.ristretto_cf("GenericsLambdas");
    assert!(
        main_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::BootstrapMethods { .. })),
        "class with lambdas/concat must emit BootstrapMethods attribute"
    );
}

#[test]
fn oracle_modern_java_14_to_25_features() {
    let modern = r#"import module java.base;

public class ModernJava {
    sealed interface Expr permits Lit, Add {}
    record Lit(int value) implements Expr {
        Lit {
            if (value < -1000) throw new IllegalArgumentException();
        }
    }
    record Add(Expr left, Expr right) implements Expr {}

    static class Parent {
        final int n;
        Parent(int n) { this.n = n; }
    }

    static class Child extends Parent {
        Child(int raw) {
            int clamped = raw < 0 ? 0 : raw;
            super(clamped);
        }
    }

    static int eval(Expr e) {
        return switch (e) {
            case Lit(int v) when v == 0 -> 0;
            case Lit(int v) -> {
                yield v;
            }
            case Add(Lit(var a), Lit(var b)) -> a + b;
            case Add(var l, var r) -> eval(l) + eval(r);
        };
    }

    static String classify(Object obj) {
        return switch (obj) {
            case Lit(var v) when v > 10 -> "big:" + v;
            case Lit(_) -> "small";
            case null, default -> "none";
        };
    }

    public static void main(String[] args) {
        String tb = """
                line1
                line2
                """;
        var expr = new Add(new Lit(20), new Add(new Lit(15), new Lit(7)));
        var child = new Child(-5);
        int _ = 99;
        System.out.println("eval=" + eval(expr));
        System.out.println("classify=" + classify(new Lit(42)) + "," + classify(new Lit(3)) + "," + classify(null));
        System.out.println("child=" + child.n + ",tb=" + tb.trim().replace("\n", "|"));
        System.out.println("recordEq=" + new Lit(5).equals(new Lit(5)) + "," + new Lit(5));
    }
}
"#;
    let Some(res) = run_differential(
        &[("ModernJava.java", modern)],
        "ModernJava",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };

    let expr_cf = res.ristretto_cf("ModernJava$Expr");
    assert!(
        expr_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::PermittedSubclasses { .. })),
        "sealed interface must emit PermittedSubclasses"
    );
    let lit_cf = res.ristretto_cf("ModernJava$Lit");
    assert!(
        lit_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::Record { .. })),
        "record must emit Record attribute"
    );

    let compact = r#"record Coffee(String name, int shots) {}

void main() {
    var order = new Coffee("Ristretto", 2);
    IO.println(order.name() + ":" + order.shots());
}
"#;
    let _ = run_differential(
        &[("CompactApp.java", compact)],
        "CompactApp",
        SourceVersion::Java25,
        &[],
        |_| {},
    );
}

#[test]
fn oracle_annotations_debug_info_parameters_and_constants() {
    let src = r#"import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.lang.reflect.Method;

public class MetaOracle {
    public static final int ANSWER = 42;
    public static final String GREETING = "hello";

    @Retention(RetentionPolicy.RUNTIME)
    public @interface Info {
        String author() default "ristretto";
        int version() default 1;
    }

    @Retention(RetentionPolicy.CLASS)
    public @interface ClassOnly {
        String value();
    }

    @Retention(RetentionPolicy.SOURCE)
    public @interface SourceOnly {
        String value();
    }

    @Info(author = "alice", version = 3)
    @ClassOnly("hidden-at-runtime")
    @SourceOnly("dropped")
    public static void work(String firstParam, int secondParam) throws IllegalArgumentException {
        if (secondParam < 0) {
            throw new IllegalArgumentException(firstParam);
        }
    }

    public static void main(String[] args) throws Exception {
        Method m = MetaOracle.class.getDeclaredMethod("work", String.class, int.class);
        Info info = m.getAnnotation(Info.class);
        System.out.println("info=" + info.author() + ":" + info.version());
        System.out.println("classOnly=" + (m.getAnnotation(ClassOnly.class) != null));
        System.out.println("sourceOnly=" + (m.getAnnotation(SourceOnly.class) != null));
        System.out.println("params=" + m.getParameters()[0].getName() + "," + m.getParameters()[1].getName());
        System.out.println("const=" + ANSWER + ":" + GREETING);
    }
}
"#;
    let Some(res) = run_differential(
        &[("MetaOracle.java", src)],
        "MetaOracle",
        SourceVersion::Java25,
        &["-g", "-parameters"],
        |opts| {
            opts.debug_info = DebugInfo::all();
            opts.parameters = true;
        },
    ) else {
        return;
    };

    let cf = res.ristretto_cf("MetaOracle");
    assert!(
        cf.attributes
            .iter()
            .any(|a| matches!(a, Attribute::SourceFile { .. }))
    );
    let answer_field = cf
        .fields
        .iter()
        .find(|f| {
            cf.constant_pool
                .try_get_utf8(f.name_index)
                .is_ok_and(|s| s == "ANSWER")
        })
        .expect("ANSWER field");
    assert!(
        answer_field
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::ConstantValue { .. }))
    );
    let work_method = cf
        .methods
        .iter()
        .find(|m| {
            cf.constant_pool
                .try_get_utf8(m.name_index)
                .is_ok_and(|s| s == "work")
        })
        .expect("work method");
    assert!(
        work_method
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::MethodParameters { .. }))
    );
    assert!(
        work_method
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::Exceptions { .. }))
    );
    assert!(
        work_method
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::RuntimeVisibleAnnotations { .. }))
    );
    assert!(
        work_method
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::RuntimeInvisibleAnnotations { .. }))
    );
    let has_lvt = work_method.attributes.iter().any(|a| {
        if let Attribute::Code { attributes, .. } = a {
            attributes
                .iter()
                .any(|sub| matches!(sub, Attribute::LocalVariableTable { .. }))
                && attributes
                    .iter()
                    .any(|sub| matches!(sub, Attribute::LineNumberTable { .. }))
        } else {
            false
        }
    });
    assert!(
        has_lvt,
        "work method must emit LineNumberTable and LocalVariableTable with -g"
    );
}

#[test]
fn oracle_jpms_module_info() {
    let mod_info = "module com.example.demo {
    requires java.logging;
    exports com.example.demo;
}
";
    let api = r#"package com.example.demo;

import java.util.logging.Logger;

public class DemoApi {
    public static Logger logger() {
        return Logger.getLogger("demo");
    }
}
"#;
    let Some(res) = run_differential(
        &[
            ("module-info.java", mod_info),
            ("com/example/demo/DemoApi.java", api),
        ],
        "",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };

    let mod_cf = res.ristretto_cf("module-info");
    assert!(mod_cf.access_flags.contains(ClassAccessFlags::MODULE));
    assert!(
        mod_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::Module { .. })),
        "module-info.class must emit Module attribute"
    );
    assert!(res.openjdk_classes.contains_key("module-info"));
}

#[test]
fn oracle_local_records_patterns_and_nested_generics() {
    let src = r#"import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.stream.Collectors;

public class LocalAndGenerics {
    static <T> List<String> mapAll(List<T> items) {
        return items.stream()
            .map(Object::toString)
            .map(String::toUpperCase)
            .collect(Collectors.toList());
    }

    static <E> List<E> copyList(List<E> xs) {
        return xs;
    }

    static <A, B> int pairSize(List<A> a, List<B> b) {
        return a.size() + b.size();
    }

    public static void main(String[] args) {
        record Value(int n) {}
        Object v = new Value(25);
        String matched = switch (v) {
            case Value(var n) -> "n=" + n;
            default -> "bad";
        };
        boolean isVal = v instanceof Value;
        List<String> empty = copyList(Collections.emptyList());
        System.out.println(matched + ":" + isVal + ":" + Value.class.getSimpleName() + ":hash=" + "😀".hashCode());
        System.out.println(mapAll(Arrays.asList("a", "b")));
        System.out.println(empty.size() + ":" + pairSize(Collections.emptyList(), Arrays.asList(1, 2)));
    }
}
"#;
    let Some(res) = run_differential(
        &[("LocalAndGenerics.java", src)],
        "LocalAndGenerics",
        SourceVersion::Java25,
        &[],
        |_| {},
    ) else {
        return;
    };
    assert!(
        res.ristretto_stdout
            .contains("n=25:true:Value:hash=1772899")
    );
    assert!(res.ristretto_stdout.contains("[A, B]"));
    assert!(res.ristretto_stdout.contains("0:2"));
}

#[test]
fn compile_paths_without_dash_d_writes_beside_each_source() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let pkg_dir = tmp.path().join("src").join("com").join("example");
    let other_dir = tmp.path().join("other");
    std::fs::create_dir_all(&pkg_dir).expect("mkdir pkg");
    std::fs::create_dir_all(&other_dir).expect("mkdir other");

    let foo_java = pkg_dir.join("Foo.java");
    let bar_java = other_dir.join("Bar.java");
    std::fs::write(
        &foo_java,
        "package com.example;\npublic class Foo { public static class Inner {} }\n",
    )
    .expect("write Foo.java");
    std::fs::write(&bar_java, "public class Bar {}\n").expect("write Bar.java");

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        output_dir: None,
        source_files: vec![foo_java, bar_java],
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let _ = compiler.compile_files().expect("compile without -d");

    assert!(
        pkg_dir.join("Foo.class").is_file(),
        "expected Foo.class beside Foo.java"
    );
    assert!(
        pkg_dir.join("Foo$Inner.class").is_file(),
        "expected Foo$Inner.class beside Foo.java"
    );
    assert!(
        other_dir.join("Bar.class").is_file(),
        "expected Bar.class beside Bar.java"
    );
}
