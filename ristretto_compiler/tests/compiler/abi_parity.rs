//! Classfile ABI metadata parity oracle, Multi-JDK (8/11/17/21/25) differential compilation &
//! execution suite, and batched `OpenJDK` `javac` oracle over `matrix.rs` negative families.

use crate::harness::{JavacOracleCase, openjdk_25_home, run_differential, run_javac_oracle_batch};
use indoc::indoc;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassFile, MethodAccessFlags};
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion, TargetVersion,
};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

/// Structural ABI snapshot extracted from a parsed [`ClassFile`] so Ristretto and `OpenJDK javac`
/// outputs can be compared deterministically independent of constant-pool ordering.
#[derive(Debug, Eq, PartialEq)]
struct ClassAbiSnapshot {
    major_version: u16,
    super_class: String,
    interfaces: BTreeSet<String>,
    signature: Option<String>,
    nest_host: Option<String>,
    nest_members: BTreeSet<String>,
    permitted_subclasses: BTreeSet<String>,
    enclosing_method: Option<(String, Option<(String, String)>)>,
    record_components: Vec<(String, String, Option<String>)>,
    /// `(inner_class, outer_class, inner_name)`
    inner_classes: BTreeSet<(String, Option<String>, Option<String>)>,
    /// Non-synthetic fields: `(name, descriptor, signature, constant_value)`
    fields: BTreeMap<String, (String, Option<String>, Option<String>)>,
    /// Non-synthetic + bridge methods: `(name, descriptor) -> (is_bridge, is_varargs, signature, param_names, exceptions)`
    methods: BTreeMap<(String, String), MethodAbi>,
    runtime_visible_annotations: BTreeSet<String>,
    runtime_invisible_annotations: BTreeSet<String>,
    has_type_annotations: bool,
    has_bootstrap_methods: bool,
}

#[derive(Debug, Eq, PartialEq)]
struct MethodAbi {
    is_bridge: bool,
    is_varargs: bool,
    signature: Option<String>,
    param_names: Vec<String>,
    exceptions: BTreeSet<String>,
    visible_annotations: BTreeSet<String>,
}

fn cp_utf8(cf: &ClassFile<'_>, idx: u16) -> String {
    if idx == 0 {
        return String::new();
    }
    cf.constant_pool
        .try_get_utf8(idx)
        .map_or_default(ristretto_classfile::JavaStr::to_rust_string)
}

fn cp_class(cf: &ClassFile<'_>, idx: u16) -> String {
    if idx == 0 {
        return String::new();
    }
    cf.constant_pool
        .try_get_class(idx)
        .map_or_default(ristretto_classfile::JavaStr::to_rust_string)
}

fn find_signature(cf: &ClassFile<'_>, attrs: &[Attribute]) -> Option<String> {
    attrs.iter().find_map(|a| match a {
        Attribute::Signature {
            signature_index, ..
        } => Some(cp_utf8(cf, *signature_index)),
        _ => None,
    })
}

fn collect_ann_types(cf: &ClassFile<'_>, attrs: &[Attribute], visible: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for attr in attrs {
        match attr {
            Attribute::RuntimeVisibleAnnotations { annotations, .. } if visible => {
                for a in annotations {
                    out.insert(cp_utf8(cf, a.type_index));
                }
            }
            Attribute::RuntimeInvisibleAnnotations { annotations, .. } if !visible => {
                for a in annotations {
                    out.insert(cp_utf8(cf, a.type_index));
                }
            }
            _ => {}
        }
    }
    out
}

fn extract_abi(cf: &ClassFile<'_>) -> ClassAbiSnapshot {
    let super_class = cp_class(cf, cf.super_class);
    let interfaces: BTreeSet<String> = cf.interfaces.iter().map(|&idx| cp_class(cf, idx)).collect();
    let signature = find_signature(cf, &cf.attributes);

    let mut nest_host = None;
    let mut nest_members = BTreeSet::new();
    let mut permitted_subclasses = BTreeSet::new();
    let mut enclosing_method = None;
    let mut record_components = Vec::new();
    let mut inner_classes = BTreeSet::new();
    let mut has_type_annotations = false;
    let mut has_bootstrap_methods = false;

    for attr in &cf.attributes {
        match attr {
            Attribute::NestHost {
                host_class_index, ..
            } => {
                nest_host = Some(cp_class(cf, *host_class_index));
            }
            Attribute::NestMembers { class_indexes, .. } => {
                for &idx in class_indexes {
                    nest_members.insert(cp_class(cf, idx));
                }
            }
            Attribute::PermittedSubclasses { class_indexes, .. } => {
                for &idx in class_indexes {
                    permitted_subclasses.insert(cp_class(cf, idx));
                }
            }
            Attribute::EnclosingMethod {
                class_index,
                method_index,
                ..
            } => {
                let cls = cp_class(cf, *class_index);
                let meth = if *method_index == 0 {
                    None
                } else {
                    cf.constant_pool
                        .try_get_name_and_type(*method_index)
                        .ok()
                        .map(|(n, d)| (cp_utf8(cf, *n), cp_utf8(cf, *d)))
                };
                enclosing_method = Some((cls, meth));
            }
            Attribute::Record { records, .. } => {
                for comp in records {
                    record_components.push((
                        cp_utf8(cf, comp.name_index),
                        cp_utf8(cf, comp.descriptor_index),
                        find_signature(cf, &comp.attributes),
                    ));
                }
            }
            Attribute::InnerClasses { classes, .. } => {
                for ic in classes {
                    let inner = cp_class(cf, ic.class_info_index);
                    let outer = (ic.outer_class_info_index != 0)
                        .then(|| cp_class(cf, ic.outer_class_info_index));
                    let name = (ic.name_index != 0).then(|| cp_utf8(cf, ic.name_index));
                    inner_classes.insert((inner, outer, name));
                }
            }
            Attribute::RuntimeVisibleTypeAnnotations { .. }
            | Attribute::RuntimeInvisibleTypeAnnotations { .. } => {
                has_type_annotations = true;
            }
            Attribute::BootstrapMethods { methods, .. } if !methods.is_empty() => {
                has_bootstrap_methods = true;
            }
            _ => {}
        }
    }

    let mut fields = BTreeMap::new();
    for f in &cf.fields {
        if f.access_flags
            .contains(ristretto_classfile::FieldAccessFlags::SYNTHETIC)
        {
            continue;
        }
        let name = cp_utf8(cf, f.name_index);
        let desc = cp_utf8(cf, f.descriptor_index);
        let sig = find_signature(cf, &f.attributes);
        let const_val = f.attributes.iter().find_map(|a| match a {
            Attribute::ConstantValue {
                constant_value_index,
                ..
            } => cf
                .constant_pool
                .get(*constant_value_index)
                .map(|c| match c {
                    ristretto_classfile::Constant::String(utf8_idx) => {
                        format!("String({:?})", cp_utf8(cf, *utf8_idx))
                    }
                    other => format!("{other:?}"),
                }),
            _ => None,
        });
        if f.attributes.iter().any(|a| {
            matches!(
                a,
                Attribute::RuntimeVisibleTypeAnnotations { .. }
                    | Attribute::RuntimeInvisibleTypeAnnotations { .. }
            )
        }) {
            has_type_annotations = true;
        }
        fields.insert(name, (desc, sig, const_val));
    }

    let mut methods = BTreeMap::new();
    for m in &cf.methods {
        let name = cp_utf8(cf, m.name_index);
        // Skip compiler-internal synthetic lambda/switch helpers (`lambda$...`, `$assertionsDisabled`, etc.),
        // while keeping bridge methods (`ACC_BRIDGE`) which ARE part of the JVM ABI!
        let is_bridge = m.access_flags.contains(MethodAccessFlags::BRIDGE);
        let is_synthetic = m.access_flags.contains(MethodAccessFlags::SYNTHETIC);
        if is_synthetic && !is_bridge {
            continue;
        }
        let desc = cp_utf8(cf, m.descriptor_index);
        let sig = find_signature(cf, &m.attributes);
        let param_names: Vec<String> = m
            .attributes
            .iter()
            .find_map(|a| match a {
                Attribute::MethodParameters { parameters, .. } => Some(
                    parameters
                        .iter()
                        .map(|p| cp_utf8(cf, p.name_index))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        let exceptions: BTreeSet<String> = m
            .attributes
            .iter()
            .find_map(|a| match a {
                Attribute::Exceptions {
                    exception_indexes, ..
                } => Some(
                    exception_indexes
                        .iter()
                        .map(|&idx| cp_class(cf, idx))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        let visible_annotations = collect_ann_types(cf, &m.attributes, true);
        if m.attributes.iter().any(|a| {
            matches!(
                a,
                Attribute::RuntimeVisibleTypeAnnotations { .. }
                    | Attribute::RuntimeInvisibleTypeAnnotations { .. }
            )
        }) {
            has_type_annotations = true;
        }
        methods.insert(
            (name, desc),
            MethodAbi {
                is_bridge,
                is_varargs: m.access_flags.contains(MethodAccessFlags::VARARGS),
                signature: sig,
                param_names,
                exceptions,
                visible_annotations,
            },
        );
    }

    ClassAbiSnapshot {
        major_version: cf.version.major(),
        super_class,
        interfaces,
        signature,
        nest_host,
        nest_members,
        permitted_subclasses,
        enclosing_method,
        record_components,
        inner_classes,
        fields,
        methods,
        runtime_visible_annotations: collect_ann_types(cf, &cf.attributes, true),
        runtime_invisible_annotations: collect_ann_types(cf, &cf.attributes, false),
        has_type_annotations,
        has_bootstrap_methods,
    }
}

#[test]
fn classfile_abi_structural_parity_against_openjdk_javac() {
    let src = indoc! {r#"
        import java.io.IOException;
        import java.lang.annotation.*;
        import java.util.*;

        @Retention(RetentionPolicy.RUNTIME)
        @Target({ElementType.TYPE, ElementType.METHOD})
        @interface RuntimeTag { String value() default "ok"; }

        @Retention(RetentionPolicy.CLASS)
        @interface ClassOnlyTag {}

        @Retention(RetentionPolicy.RUNTIME)
        @Target(ElementType.TYPE_USE)
        @interface TypeUseTag {}

        @RuntimeTag("root")
        @ClassOnlyTag
        public sealed class AbiSuite<T extends Number & Comparable<T>> permits AbiSuite.Child {
            public static final int MAGIC = 0xCAFE;
            public static final String GREETING = "hello";

            public record Pair<A, B>(A first, B second) {}

            public static final class Child extends AbiSuite<Integer> {
                @Override
                @RuntimeTag("override")
                public Integer transform(@TypeUseTag Integer input, String... labels) throws IOException {
                    return input + labels.length;
                }
            }

            public T transform(T input, String... labels) throws IOException {
                return input;
            }

            public static String runDemo() throws IOException {
                Child c = new Child();
                AbiSuite<Integer> base = c;
                Pair<String, Integer> p = new Pair<>("k", base.transform(40, "a", "b"));
                Runnable localRunner = new Runnable() {
                    @Override public void run() {}
                };
                localRunner.run();
                java.util.function.IntUnaryOperator inc = x -> x + 1;
                return p.first() + ":" + inc.applyAsInt(p.second()) + ":" + MAGIC + ":" + GREETING;
            }

            public static void main(String[] args) throws IOException {
                System.out.println(runDemo());
            }
        }
    "#};

    let Some(diff) = run_differential(
        &[("AbiSuite.java", src)],
        "AbiSuite",
        SourceVersion::Java25,
        &["-parameters"],
        |o| o.parameters = true,
    ) else {
        return;
    };

    assert_eq!(
        diff.ristretto_classes.keys().collect::<BTreeSet<_>>(),
        diff.openjdk_classes.keys().collect::<BTreeSet<_>>(),
        "emitted class file set diverged from OpenJDK javac"
    );

    for class_name in diff.ristretto_classes.keys() {
        let r_cf = diff.ristretto_cf(class_name);
        let o_cf = diff.openjdk_cf(class_name);
        let r_abi = extract_abi(&r_cf);
        let o_abi = extract_abi(&o_cf);

        assert_eq!(
            r_abi.major_version, o_abi.major_version,
            "{class_name} major_version"
        );
        assert_eq!(
            r_abi.super_class, o_abi.super_class,
            "{class_name} super_class"
        );
        assert_eq!(
            r_abi.interfaces, o_abi.interfaces,
            "{class_name} interfaces"
        );
        assert_eq!(r_abi.signature, o_abi.signature, "{class_name} Signature");
        assert_eq!(r_abi.nest_host, o_abi.nest_host, "{class_name} NestHost");
        assert_eq!(
            r_abi.nest_members, o_abi.nest_members,
            "{class_name} NestMembers"
        );
        assert_eq!(
            r_abi.permitted_subclasses, o_abi.permitted_subclasses,
            "{class_name} PermittedSubclasses"
        );
        assert_eq!(
            r_abi.enclosing_method, o_abi.enclosing_method,
            "{class_name} EnclosingMethod"
        );
        assert_eq!(
            r_abi.record_components, o_abi.record_components,
            "{class_name} Record"
        );
        assert_eq!(
            r_abi.fields, o_abi.fields,
            "{class_name} fields + ConstantValue"
        );
        assert_eq!(
            r_abi.methods, o_abi.methods,
            "{class_name} methods + bridges + varargs + MethodParameters + Exceptions"
        );
        assert_eq!(
            r_abi.runtime_visible_annotations, o_abi.runtime_visible_annotations,
            "{class_name} RuntimeVisibleAnnotations"
        );
        assert_eq!(
            r_abi.runtime_invisible_annotations, o_abi.runtime_invisible_annotations,
            "{class_name} RuntimeInvisibleAnnotations"
        );
        assert_eq!(
            r_abi.has_type_annotations, o_abi.has_type_annotations,
            "{class_name} TypeAnnotations"
        );
        assert_eq!(
            r_abi.has_bootstrap_methods, o_abi.has_bootstrap_methods,
            "{class_name} BootstrapMethods"
        );
        // Every InnerClasses entry emitted by javac for this class's declared nested types must exist.
        for ic in &o_abi.inner_classes {
            if ic.0.starts_with("AbiSuite") {
                assert!(
                    r_abi.inner_classes.contains(ic),
                    "{class_name} missing InnerClasses entry {ic:?}; actual: {:?}",
                    r_abi.inner_classes
                );
            }
        }
    }
}

#[test]
fn batched_javac_oracle_verifies_matrix_negative_families() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    // Verify up to 8 negative cases per matrix family (~250+ programs across all 41 families)
    // in ONE JVM process to guarantee zero false rejections relative to real OpenJDK 25 javac.
    let mut cases = crate::matrix::sample_negative_oracle_cases(8);
    // Also add representative multi-file and --release negative cases.
    cases.push(JavacOracleCase {
        id: "release11_rejects_record".to_string(),
        flags: vec!["--release".to_string(), "11".to_string()],
        files: vec![(
            "R.java".to_string(),
            "public record R(int x) {}".to_string(),
        )],
        expect_accept: false,
    });
    cases.push(JavacOracleCase {
        id: "release8_rejects_string_is_blank".to_string(),
        flags: vec!["--release".to_string(), "8".to_string()],
        files: vec![(
            "Api.java".to_string(),
            "public class Api { boolean f(String s) { return s.isBlank(); } }".to_string(),
        )],
        expect_accept: false,
    });
    assert!(cases.len() >= 150, "expected >= 150 sampled oracle cases");
    run_javac_oracle_batch(jdk_home, &cases);
}

#[test]
#[ignore = "full 5,400+ matrix negative oracle; run in nightly CI or via --ignored"]
fn batched_javac_oracle_verifies_all_matrix_negatives() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let cases = crate::matrix::sample_negative_oracle_cases(usize::MAX);
    assert!(cases.len() > 4_000);
    run_javac_oracle_batch(jdk_home, &cases);
}

#[test]
fn multi_jdk_8_to_25_differential_compile_and_execute() {
    let fixtures: &[(u32, SourceVersion, &str, &str)] = &[
        (
            8,
            SourceVersion::Java8,
            "Jdk8Demo",
            indoc! {r#"
                import java.util.*;
                import java.util.stream.*;
                public class Jdk8Demo {
                    public static void main(String[] args) {
                        List<Integer> nums = Arrays.asList(1, 2, 3, 4);
                        int sum = nums.stream().map(x -> x * 2).reduce(0, Integer::sum);
                        System.out.println("jdk8:" + sum);
                    }
                }
            "#},
        ),
        (
            11,
            SourceVersion::Java11,
            "Jdk11Demo",
            indoc! {r#"
                import java.util.*;
                public class Jdk11Demo {
                    public static void main(String[] args) {
                        var items = List.of("a", "  ", "b");
                        long nonBlank = items.stream().filter(s -> !s.isBlank()).count();
                        System.out.println("jdk11:" + nonBlank + ":" + "x".repeat(3));
                    }
                }
            "#},
        ),
        (
            17,
            SourceVersion::Java17,
            "Jdk17Demo",
            indoc! {r#"
                public class Jdk17Demo {
                    sealed interface Expr permits Lit, Add {}
                    record Lit(int v) implements Expr {}
                    record Add(Expr l, Expr r) implements Expr {}
                    static int eval(Expr e) {
                        if (e instanceof Lit l) return l.v();
                        Add a = (Add) e;
                        return eval(a.l()) + eval(a.r());
                    }
                    public static void main(String[] args) {
                        String tb = """
                                hi
                                """;
                        System.out.println("jdk17:" + eval(new Add(new Lit(10), new Lit(32))) + ":" + tb.trim());
                    }
                }
            "#},
        ),
        (
            21,
            SourceVersion::Java21,
            "Jdk21Demo",
            indoc! {r#"
                public class Jdk21Demo {
                    record Box(Object v) {}
                    static String describe(Object o) {
                        return switch (o) {
                            case Box(Integer i) when i > 0 -> "pos:" + i;
                            case Box(String s) -> "str:" + s;
                            case null, default -> "other";
                        };
                    }
                    public static void main(String[] args) {
                        System.out.println("jdk21:" + describe(new Box(7)) + ":" + describe(new Box("ok")) + ":" + describe(null));
                    }
                }
            "#},
        ),
        (
            25,
            SourceVersion::Java25,
            "Jdk25Demo",
            indoc! {r#"
                public class Jdk25Demo {
                    static class Base {
                        final int v;
                        Base(int v) { this.v = v; }
                    }
                    static class Sub extends Base {
                        final int doubled;
                        Sub(int x) {
                            int checked = x > 0 ? x : 1;
                            this.doubled = checked * 2;
                            super(checked);
                        }
                    }
                    public static void main(String[] args) {
                        Sub s = new Sub(21);
                        System.out.println("jdk25:" + s.v + ":" + s.doubled);
                    }
                }
            "#},
        ),
    ];

    let mut tested_jdks = 0usize;
    for &(major, version, main_class, src) in fixtures {
        let req_paths: &[&str] = if major == 8 { &[] } else { &["lib/modules"] };
        let Some(jdk_home) =
            ristretto_test_util::jdk::find_openjdk_home(major, &["javac", "java"], req_paths)
        else {
            continue;
        };
        tested_jdks += 1;

        let compiler = Compiler::new(CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: version,
            target_version: TargetVersion(version),
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            use_default_class_path: false,
            ..CompilerOptions::default()
        })
        .unwrap_or_else(|e| panic!("init compiler for JDK {major}: {e}"));

        let filename = format!("{main_class}.java");
        let output = compiler
            .compile_sources(&[SourceUnit::new(&filename, src)])
            .unwrap_or_else(|e| panic!("ristretto_compiler failed on JDK {major}:\n{e}"));

        let tmp_r = tempfile::tempdir().expect("tempdir r");
        let tmp_o = tempfile::tempdir().expect("tempdir o");
        let tmp_src = tempfile::tempdir().expect("tempdir src");
        for (name, bytes) in &output.classes {
            ClassFile::from_bytes(bytes.as_slice())
                .and_then(|cf| cf.verify())
                .unwrap_or_else(|e| panic!("JDK {major} verify {name}: {e}"));
            let dst = tmp_r
                .path()
                .join(format!("{}.class", name.replace('.', "/")));
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p).expect("mkdir");
            }
            std::fs::write(&dst, bytes).expect("write class");
        }

        let src_path = tmp_src.path().join(&filename);
        std::fs::write(&src_path, src).expect("write src");
        let javac_bin = ristretto_test_util::jdk::tool_path(&jdk_home, "javac");
        let jc = Command::new(&javac_bin)
            .arg("-d")
            .arg(tmp_o.path())
            .arg(&src_path)
            .output()
            .expect("run host javac");
        assert!(
            jc.status.success(),
            "JDK {major} javac failed:\n{}",
            String::from_utf8_lossy(&jc.stderr)
        );

        let jvm_bin = ristretto_test_util::jdk::tool_path(&jdk_home, "java");
        let r_run = Command::new(&jvm_bin)
            .arg("-XX:-UsePerfData")
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(tmp_r.path())
            .arg(main_class)
            .output()
            .expect("run java on ristretto output");
        assert!(
            r_run.status.success(),
            "JDK {major} java -Xverify:all failed on ristretto output:\n{}",
            String::from_utf8_lossy(&r_run.stderr)
        );
        let o_run = Command::new(&jvm_bin)
            .arg("-XX:-UsePerfData")
            .arg("-Xverify:all")
            .arg("-cp")
            .arg(tmp_o.path())
            .arg(main_class)
            .output()
            .expect("run java on openjdk output");
        assert!(
            o_run.status.success(),
            "JDK {major} java failed on openjdk output"
        );

        assert_eq!(
            String::from_utf8_lossy(&r_run.stdout).replace("\r\n", "\n"),
            String::from_utf8_lossy(&o_run.stdout).replace("\r\n", "\n"),
            "JDK {major} runtime stdout diverged"
        );
    }

    if ristretto_test_util::jdk::strict_jdk_required() {
        assert!(
            tested_jdks >= 1,
            "expected at least JDK 25 to be tested under strict CI mode"
        );
    }
}
