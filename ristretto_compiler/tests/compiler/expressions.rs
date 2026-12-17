//! Independent conversion and operator tables (JLS 4, 5 and 15).
use super::Corpus;

// Widening destinations including identity. No compiler type, conversion or
// promotion helper is used to generate the expectations.
const SCALARS: [(&str, &str, &[&str]); 8] = [
    ("boolean", "Boolean", &["boolean"]),
    (
        "byte",
        "Byte",
        &["byte", "short", "int", "long", "float", "double"],
    ),
    (
        "short",
        "Short",
        &["short", "int", "long", "float", "double"],
    ),
    (
        "char",
        "Character",
        &["char", "int", "long", "float", "double"],
    ),
    ("int", "Integer", &["int", "long", "float", "double"]),
    ("long", "Long", &["long", "float", "double"]),
    ("float", "Float", &["float", "double"]),
    ("double", "Double", &["double"]),
];

fn operands() -> impl Iterator<Item = (&'static str, &'static str)> {
    SCALARS.into_iter().flat_map(|(p, b, _)| [(p, p), (b, p)])
}

fn numeric_result(a: &str, b: &str) -> &'static str {
    ["double", "float", "long"]
        .into_iter()
        .find(|&t| a == t || b == t)
        .unwrap_or("int")
}

fn conversions(cases: &mut Corpus) {
    for (src, a) in operands() {
        let (_, _, wider) = SCALARS.iter().find(|s| s.0 == a).expect("scalar");
        for (dst, b) in operands() {
            let assignment = if dst == b { wider.contains(&b) } else { a == b };
            let cast = if src == a && dst == b {
                (a == "boolean") == (b == "boolean")
            } else {
                assignment
            };
            let id = format!("{src}-{dst}");
            cases.check(
                format!("assignment/{id}"),
                format!("class Probe {{ void f({src} a) {{ {dst} b = a; }} }}"),
                assignment,
            );
            cases.check(
                format!("invocation/{id}"),
                format!("class Probe {{ void take({dst} b) {{}} void f({src} a) {{ take(a); }} }}"),
                assignment,
            );
            cases.check(
                format!("return/{id}"),
                format!("class Probe {{ {dst} f({src} a) {{ return a; }} }}"),
                assignment,
            );
            cases.check(
                format!("cast/{id}"),
                format!("class Probe {{ {dst} f({src} a) {{ return ({dst})a; }} }}"),
                cast,
            );
            cases.check(
                format!("arrays/{id}"),
                format!("class Probe {{ {dst}[] f({src}[] a) {{ return a; }} }}"),
                src == dst,
            );
        }
        for (dst, valid) in [
            ("Number", !matches!(a, "char" | "boolean")),
            ("Object", true),
            ("java.io.Serializable", true),
            ("String", false),
        ] {
            cases.check(
                format!("boxing/{src}-{dst}"),
                format!("class Probe {{ {dst} f({src} a) {{ return a; }} }}"),
                valid,
            );
        }
        cases.check(
            format!("null/{src}"),
            format!("class Probe {{ {src} f() {{ return null; }} }}"),
            src != a,
        );
        for n in [
            -65536, -32769, -32768, -129, -128, -1, 0, 1, 127, 128, 255, 256, 32767, 32768, 65535,
            65536,
        ] {
            let legal = match a {
                "boolean" => false,
                "byte" => i8::try_from(n).is_ok(),
                "char" => u16::try_from(n).is_ok(),
                "short" => i16::try_from(n).is_ok(),
                _ => src == a || a == "int",
            };
            cases.check(
                format!("constants/{src}-{n}"),
                format!("class Probe {{ static final int N = {n}; {src} f() {{ return N; }} }}"),
                legal,
            );
        }
    }
}

fn operators(cases: &mut Corpus) {
    for (left, a) in operands() {
        let scalar = a != "boolean";
        let integral = scalar && !matches!(a, "float" | "double");
        for (op, valid) in [
            ("+", scalar),
            ("-", scalar),
            ("!", !scalar),
            ("~", integral),
            ("++", scalar),
            ("--", scalar),
        ] {
            cases.check(
                format!("unary/{op}/{left}"),
                format!("class Probe {{ Object f({left} v) {{ return {op}v; }} }}"),
                valid,
            );
        }
        for op in ["++", "--"] {
            cases.check(
                format!("postfix/{op}/{left}"),
                format!("class Probe {{ {left} f({left} v) {{ return v{op}; }} }}"),
                scalar,
            );
        }
        for (right, b) in operands() {
            let numeric = scalar && b != "boolean";
            let integers = integral && !matches!(b, "float" | "double" | "boolean");
            let booleans = !scalar && b == "boolean";
            let promoted = numeric_result(a, b);
            let shifted = if a == "long" { "long" } else { "int" };
            for op in [
                "+", "-", "*", "/", "%", "&", "|", "^", "<<", ">>", ">>>", "<", "<=", ">", ">=",
                "==", "!=", "&&", "||",
            ] {
                let (valid, ty, compound) = match op {
                    "&" | "|" | "^" => (
                        integers || booleans,
                        if booleans { "boolean" } else { promoted },
                        true,
                    ),
                    "<<" | ">>" | ">>>" => (integers, shifted, true),
                    "&&" | "||" => (booleans, "boolean", false),
                    "==" | "!=" => (
                        (numeric || booleans) && (left == a || right == b || a == b),
                        "boolean",
                        false,
                    ),
                    "<" | "<=" | ">" | ">=" => (numeric, "boolean", false),
                    _ => (numeric, promoted, true),
                };
                cases.check(
                    format!("binary/{left}/{op}/{right}"),
                    format!("class Probe {{ {ty} f({left} x, {right} y) {{ return x {op} y; }} }}"),
                    valid,
                );
                if compound {
                    cases.check(format!("compound/{left}/{op}=/{right}"),
                        format!("class Probe {{ {left} f({left} x, {right} y) {{ x {op}= y; return x; }} }}"),
                        valid && (left==a || ty==a));
                }
            }
        }
    }
}

fn arrays(cases: &mut Corpus) {
    for (src, targets) in [
        (
            "int[]",
            &["Object", "Cloneable", "java.io.Serializable", "int[]"][..],
        ),
        (
            "int[][]",
            &[
                "Object",
                "Cloneable",
                "java.io.Serializable",
                "Object[]",
                "Cloneable[]",
                "int[][]",
            ],
        ),
        (
            "String[]",
            &[
                "Object",
                "Cloneable",
                "java.io.Serializable",
                "Object[]",
                "CharSequence[]",
                "String[]",
            ],
        ),
        (
            "String[][]",
            &[
                "Object",
                "Cloneable",
                "java.io.Serializable",
                "Object[]",
                "Cloneable[]",
                "Object[][]",
                "String[][]",
            ],
        ),
    ] {
        for dst in [
            "Object",
            "Cloneable",
            "java.io.Serializable",
            "Object[]",
            "Cloneable[]",
            "int[]",
            "int[][]",
            "String[]",
            "String[][]",
            "CharSequence[]",
            "Object[][]",
            "long[]",
        ] {
            cases.check(
                format!("array-super/{src}-{dst}"),
                format!("class Probe {{ {dst} f({src}[] v) {{ return v[0]; }} }}"),
                targets.contains(&dst),
            );
        }
    }
    for rank in 1..=5 {
        for bits in 0..(1 << rank) {
            let dims: String = (0..rank)
                .map(|i| if bits & (1 << i) == 0 { "[]" } else { "[2]" })
                .collect();
            for init in ["", "{}"] {
                let valid = if init.is_empty() {
                    bits != 0 && bits & (bits + 1) == 0
                } else {
                    bits == 0
                };
                cases.check(
                    format!("dimensions/{dims}{init}"),
                    format!("class Probe {{ Object a = new long{dims}{init}; }}"),
                    valid,
                );
            }
        }
    }
    for (ty, p) in operands() {
        let valid = matches!(p, "byte" | "short" | "char" | "int");
        for (kind, expr) in [
            ("size", "new Object[n]"),
            ("read", "a[n]"),
            ("write", "a[n] = null"),
        ] {
            cases.check(
                format!("index/{kind}/{ty}"),
                format!("class Probe {{ Object f(Object[] a, {ty} n) {{ return {expr}; }} }}"),
                valid,
            );
        }
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    conversions(cases);
    operators(cases);
    arrays(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
