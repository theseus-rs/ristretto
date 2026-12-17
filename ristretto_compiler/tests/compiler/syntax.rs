//! Lexical boundaries, grammar and contextual names.
use super::Corpus;

fn lexical(cases: &mut Corpus) {
    for (kind, good, bad, diagnostic) in [
        ("hex", "0x7fff_ffff", "0x_7fff", "J0001 illegal underscore"),
        (
            "binary",
            "0b1010__0101",
            "0b10_2",
            "J0001 illegal underscore || J0002 ';' expected",
        ),
        ("octal", "0_7", "0_9", "J0200 integer number too large: 0_9"),
        (
            "decimal",
            "2_147_483_647",
            "2147483648",
            "J0200 integer number too large: 2147483648",
        ),
        (
            "signed-min",
            "-2147483648",
            "-2147483649",
            "J0200 integer number too large: -2147483649",
        ),
        (
            "long",
            "9223372036854775807L",
            "9223372036854775808L",
            "J0200 integer number too large: 9223372036854775808L",
        ),
        (
            "hex-long",
            "0xffff_ffff_ffff_ffffL",
            "0x1_ffff_ffff_ffff_ffffL",
            "J0200 integer number too large: 0x1_ffff_ffff_ffff_ffffL",
        ),
        (
            "exponent",
            "3.1e+3",
            "3.1e+",
            "J0001 malformed floating-point literal || J0200 malformed floating-point literal: 3.1e+",
        ),
        (
            "hex-float",
            "0x1.0p4",
            "0x1.0",
            "J0200 malformed floating-point literal: 0x1.0 || J0001 malformed floating-point literal: hex float requires binary exponent 'p'",
        ),
        (
            "precision",
            "9_0.1_2f",
            "9_0._12f",
            "J0001 illegal underscore",
        ),
        (
            "float-overflow",
            "0x1.fffffep127f",
            "0x1p128f",
            "J0200 floating-point number too large: 0x1p128f",
        ),
        (
            "double-underflow",
            "0x1p-1074",
            "0x1p-1075",
            "J0200 floating-point number too small: 0x1p-1075",
        ),
        (
            "character",
            r"'\377'",
            r"'\400'",
            "J0002 unclosed character literal",
        ),
        (
            "escape",
            r#""\b\t\f\r\n\s""#,
            r#""\q""#,
            "J0002 illegal escape character: '\\q'",
        ),
        (
            "unicode",
            r"'\uuuu0067'",
            r"'\u006x'",
            "J0002 illegal escape character: '\\u' || J0001 illegal unicode escape",
        ),
        (
            "text-block",
            "\"\"\"\n  snow\n  \"\"\"",
            "\"\"\"snow\"\"\"",
            "J0001 illegal text block open delimiter sequence, missing line terminator",
        ),
    ] {
        cases.pair(
            &format!("literals/{kind}"),
            "class Probe { Object item = #; }",
            good,
            bad,
            diagnostic,
        );
    }
    for (kind, good, bad, diagnostic) in [
        (
            "unit",
            "/* frozen */",
            "/* frozen",
            "J0001 unclosed comment || J0002 '}' expected",
        ),
        (
            "line",
            r"//skip\u000a",
            r"//skip\u000d?",
            "J0002 type expected",
        ),
        (
            "doc",
            "/** {@code tag} */",
            "/** {@code tag} ",
            "J0001 unclosed comment || J0002 '}' expected",
        ),
        (
            "markdown",
            "/// @since 25\r\n",
            "/// @since 25\r\n^",
            "J0002 type expected",
        ),
        (
            "translation",
            r"cl\u0061ss Nested {}",
            r"cl\u00x1ss Nested {}",
            "J0100 cannot find symbol || J0001 illegal character: '\\' || J0001 illegal unicode escape || J0100 cannot find symbol || J0002 ';' expected",
        ),
    ] {
        cases.pair(
            &format!("comments/{kind}"),
            "class Probe { # int n; }",
            good,
            bad,
            diagnostic,
        );
    }
    for (i, id) in [
        "$scale",
        "_value",
        "π",
        "数",
        "A\u{301}",
        "₹rate",
        "‿edge",
        "a٠",
        "h\u{200c}i",
        "𝛌",
        "λⅨ",
        "e\u{feff}f",
    ]
    .iter()
    .enumerate()
    {
        cases.check(
            format!("unicode/part-{i}"),
            format!("class Probe {{ int {id}; int value(){{return {id};}} }}"),
            true,
        );
    }
    for id in [
        "_",
        "class",
        "if",
        "do",
        "goto",
        "const",
        "null",
        "false",
        "true",
        "boolean",
        "default",
        "yield",
        "record",
        "sealed",
        "permits",
        "var",
        "when",
        "module",
        "open",
        "requires",
        "exports",
        "provides",
        "with",
        "transitive",
        "to",
        "uses",
        "opens",
    ] {
        cases.check(
            format!("keywords/{id}"),
            format!("class Probe {{ int {id}; }}"),
            !matches!(
                id,
                "_" | "class"
                    | "if"
                    | "do"
                    | "goto"
                    | "const"
                    | "null"
                    | "false"
                    | "true"
                    | "boolean"
                    | "default"
            ),
        );
    }
}

fn grammar(cases: &mut Corpus) {
    for (name, template, good, bad, diagnostic) in [
        (
            "paren",
            "class Probe { int x = #; }",
            "(8+2)*3",
            "(8+2*3",
            "J0002 ')' expected",
        ),
        (
            "receiver",
            "class Probe { void f(#){} }",
            "Probe this, int i",
            "int i, Probe this",
            "J0002 identifier expected",
        ),
        (
            "nested-close",
            "class Probe { java.util.Map<String,java.util.List<# f; }",
            "Long>>",
            "Long>",
            "J0002 '>' expected",
        ),
        (
            "varargs",
            "class Probe { void f(#){} }",
            "int i, long... rest",
            "long... rest, int i",
            "J0002 variable-arity parameter must be last",
        ),
        (
            "trailing",
            "class Probe { void f(){f(#);} }",
            "",
            " ,",
            "J0002 expression expected || J0002 argument expected",
        ),
        (
            "ternary",
            "class Probe { int f(boolean t,int x){return t ? 3 : #;} }",
            "(x=8)",
            "x=8",
            "J0200 unexpected type: required variable, found value",
        ),
        (
            "diamond",
            "class Probe { java.util.Set<#> ids = new java.util.HashSet<>(); }",
            "Long",
            "",
            "J0002 type argument expected",
        ),
        (
            "lambda",
            "class Probe { java.util.function.IntBinaryOperator f = (#) -> x+y; }",
            "var x,var y",
            "var x,int y",
            "J0002 cannot mix 'var' and explicitly typed lambda parameters",
        ),
        (
            "try",
            "class Probe { void f(){ try {} # } }",
            "finally {}",
            "",
            "J0002 'try' without 'catch', 'finally' or resource declarations",
        ),
        (
            "catch",
            "class Probe { void f(){try{} catch(# e){} } }",
            "RuntimeException | Error",
            "RuntimeException |",
            "J0100 cannot find symbol || J0002 identifier expected",
        ),
        (
            "do",
            "class Probe { void f(boolean b){do {} #;} }",
            "while(b)",
            "while()",
            "J0002 expression expected",
        ),
        (
            "enhanced-for",
            "class Probe { void f(int[] a){for(int i # a){} } }",
            ":",
            "=",
            "J0200 incompatible types: int[] cannot be converted to int || J0002 ';' expected",
        ),
        (
            "record",
            "record Probe(int a#) {}",
            "",
            ",",
            "J0002 record component expected",
        ),
        (
            "array",
            "class Probe { int[] p = {#}; }",
            "1,2,",
            "1,,2",
            "J0002 expression expected",
        ),
        (
            "statement",
            "class Probe { void f(int i){ #; } }",
            "i++",
            "i + 1",
            "J0002 not a statement",
        ),
        (
            "array-ref",
            "class Probe { java.util.function.IntFunction<int[]> f = #; }",
            "int[]::new",
            "int[]::",
            "J0002 identifier expected || J0201 invalid method reference: cannot find matching method <error> in java.lang.Object",
        ),
        (
            "switch",
            "class Probe { int f(int a){return switch(a){case 0 -> 1; default # 2;};} }",
            "->",
            ":",
            "J0300 switch expression completes without providing a value || J0002 different case kinds used in the switch || J0002 not a statement",
        ),
        (
            "type-params",
            "class Probe<#> {}",
            "T extends Number & Runnable",
            "T extends Number &",
            "J0002 type expected",
        ),
        (
            "missing-type",
            "class Probe { # value; }",
            "String",
            "void",
            "J0002 'void' type not allowed here",
        ),
        (
            "anonymous",
            "class Probe { Runnable r = new Runnable(){ # }; }",
            "public void run(){}",
            "public void run(}",
            "J0202 <anonymous Runnable> is not abstract and does not override abstract method run() in java.lang.Runnable || J0203 missing method body, or declare abstract || J0002 type expected || J0002 ';' expected || J0002 class, interface, enum, or record expected",
        ),
    ] {
        cases.pair(&format!("grammar/{name}"), template, good, bad, diagnostic);
    }
}

fn contextual_names(cases: &mut Corpus) {
    // A restricted type identifier is still a valid field, label, local,
    // package component, and qualified method name.
    for name in [
        "yield",
        "var",
        "record",
        "sealed",
        "permits",
        "when",
        "module",
        "requires",
        "opens",
        "to",
        "exports",
        "provides",
        "with",
        "uses",
        "transitive",
        "open",
    ] {
        for (kind, template) in [
            ("label", "class Probe { void run(){ #: { break #; } } }"),
            ("parameter", "class Probe { int f(int #){return #;} }"),
            (
                "method",
                "class Probe { int #(){return 4;} int get(){return this.#();} }",
            ),
            ("local", "class Probe { int f(){int #=1; return #;} }"),
            ("type", "class Probe { class # {} }"),
        ] {
            let valid = kind != "type"
                || !matches!(name, "yield" | "var" | "record" | "sealed" | "permits");
            cases.check(
                format!("contextual/{name}/{kind}"),
                template.replace('#', name),
                valid,
            );
        }
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    lexical(cases);
    grammar(cases);
    contextual_names(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
