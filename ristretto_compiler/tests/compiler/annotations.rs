//! Annotation elements, targets and type-use locations.
use super::Corpus;

fn annotations(cases: &mut Corpus) {
    for (target, form) in [
        ("TYPE", "# class Probe {}"),
        ("FIELD", "class Probe { # int y; }"),
        ("METHOD", "class Probe { # void ping(){} }"),
        ("PARAMETER", "class Probe { void put(# int p){} }"),
        ("CONSTRUCTOR", "class Probe { # Probe(){} }"),
        ("LOCAL_VARIABLE", "class Probe { void f(){ # int k=1; } }"),
        ("ANNOTATION_TYPE", "# @interface Probe {}"),
        ("RECORD_COMPONENT", "record Probe(# int n) {}"),
    ] {
        for allowed in [
            "TYPE",
            "FIELD",
            "METHOD",
            "PARAMETER",
            "CONSTRUCTOR",
            "LOCAL_VARIABLE",
            "ANNOTATION_TYPE",
            "RECORD_COMPONENT",
        ] {
            // Record components propagate to the synthesized field, accessor and parameter.
            let valid = allowed == target
                || target == "ANNOTATION_TYPE" && allowed == "TYPE"
                || target == "RECORD_COMPONENT"
                    && matches!(allowed, "FIELD" | "METHOD" | "PARAMETER");
            cases.check(format!("targets/{allowed}/{target}"),format!(
                "import java.lang.annotation.*; @Target(ElementType.{allowed}) @interface Mark {{}} {}",form.replace('#',"@Mark")),valid);
        }
    }
    for (id, template, yes, no, diagnostic) in [
        (
            "element",
            "@interface Tag { # value(); } class Probe {}",
            "Class<?>",
            "Object",
            "J0200 invalid type java.lang.Object for annotation member",
        ),
        (
            "constant",
            "@interface Tag { int value(); } @Tag(Probe.N) class Probe { static # int N=8; }",
            "final",
            "",
            "J0200 invalid annotation element value",
        ),
        (
            "required",
            "@interface Tag { String label(); } @Tag(#) class Probe {}",
            r#"label="unit""#,
            "",
            "J0200 missing value for annotation element label",
        ),
        (
            "unknown",
            "@interface Tag { int value(); } @Tag(#=9) class Probe {}",
            "value",
            "cost",
            "J0200 missing value for annotation element value || J0200 invalid or duplicate annotation element: cost",
        ),
        (
            "default",
            "@interface Tag { int value() default #; } @Tag class Probe {}",
            "2+2",
            r#""a""#,
            "J0200 incompatible types: java.lang.String cannot be converted to int",
        ),
        (
            "duplicate",
            "@interface Tag {} @Tag # class Probe {}",
            "@Deprecated",
            "@Tag",
            "J0101 duplicate non-repeatable annotation",
        ),
        (
            "enum",
            "enum Choice { A,B } @interface Tag { Choice value(); } @Tag(#) class Probe {}",
            "Choice.A",
            "null",
            "J0200 invalid annotation element value",
        ),
        (
            "array",
            "@interface Tag { long[] value(); } @Tag({#}) class Probe {}",
            "1,2,3",
            "1,false",
            "J0200 incompatible types: boolean cannot be converted to long",
        ),
        (
            "nested",
            "@interface Tag { Deprecated value(); } @Tag(#) class Probe {}",
            "@Deprecated",
            "@Override",
            "J0200 accessible annotation type required",
        ),
    ] {
        cases.pair(&format!("annotations/{id}"), template, yes, no, diagnostic);
    }
}

fn annotation_positions(cases: &mut Corpus) {
    for (kind, template) in [
        (
            "argument",
            "class Probe { java.util.Map<String, # Long> x; }",
        ),
        ("array", "class Probe { String # [] value; }"),
        ("bound", "class Probe<T extends # Runnable> {}"),
        (
            "implements",
            "abstract class Probe implements # Runnable {}",
        ),
        ("parameter", "class Probe {void f(String # [] items){}}"),
        (
            "wildcard",
            "class Probe { java.util.List<# ? extends Number> list; }",
        ),
        (
            "cast",
            "class Probe { Object f(Object x){return (# String)x;} }",
        ),
        (
            "instanceof",
            "class Probe { boolean f(Object v){return v instanceof # String;} }",
        ),
        ("qualified", "class Probe { java.lang.# String x; }"),
        ("throws", "class Probe {void run() throws # Exception {}}"),
        ("receiver", "class Probe { int f(# Probe this){return 1;} }"),
        (
            "constructor",
            "class Probe { Object f(){return new # Object();} }",
        ),
    ] {
        for target in ["TYPE_USE", "TYPE_PARAMETER", "METHOD"] {
            let source = format!(
                "import java.lang.annotation.*; @Target(ElementType.{target}) @interface Ink {{}} {}",
                template.replace('#', "@Ink")
            );
            cases.check(
                format!("type-use/{kind}/{target}"),
                source,
                target == "TYPE_USE",
            );
        }
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    annotations(cases);
    annotation_positions(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
