//! Record patterns and switch exhaustiveness.
use super::Corpus;

fn patterns(cases: &mut Corpus) {
    for (name, template, good, bad, diagnostic) in [
        (
            "enum",
            "enum Axis{X,Y} class Probe {int f(Axis a){return switch(a){case X->1; #};}}",
            "case Y->2;",
            "",
            "J0204 the switch expression does not cover all possible input values",
        ),
        (
            "sealed",
            "sealed interface S permits A,B {} final class A implements S {} final class B implements S {} class Probe {int f(S s){return switch(s){case A a->1; #};}}",
            "case B b->2;",
            "",
            "J0204 the switch expression does not cover all possible input values",
        ),
        (
            "default",
            "class Probe {int f(int a){return switch(a){case 1->2; #};}}",
            "default->0;",
            "case 2->0;",
            "J0204 the switch expression does not cover all possible input values",
        ),
        (
            "duplicate",
            "class Probe {int f(int a){return switch(a){case 4->1; case #->0;default->2;};}}",
            "5",
            "2+2",
            "J0101 duplicate case label",
        ),
        (
            "guard",
            "class Probe {int f(Object o){return switch(o){case String s when # -> 2; default -> 0;};}}",
            "s.isEmpty()",
            "s.length()",
            "J0210 incompatible types: required `boolean`, provided `int`",
        ),
        (
            "dominance",
            "class Probe {int f(Object o){return switch(o){case CharSequence c # -> 1;case String s->2;default->3;};}}",
            "when c.length()>2",
            "",
            "J0200 this case label is dominated by a preceding case label",
        ),
        (
            "null",
            "class Probe {int f(# n){return switch(n){case null->1;default->2;};}}",
            "Integer",
            "int",
            "J0200 null cannot be converted to int",
        ),
        (
            "yield",
            "class Probe {int f(int n){return switch(n){default->{#;}};}}",
            "yield n",
            "return n",
            "J0300 attempt to return out of a switch expression",
        ),
        (
            "mixed",
            "class Probe {int f(int n){return switch(n){case 1 -> 2;default #};}}",
            "-> 3;",
            ": yield 3;",
            "J0002 different case kinds used in the switch",
        ),
        (
            "record-count",
            "record Cell(int x,int y) {} class Probe {boolean f(Object c){return c instanceof Cell(#);} }",
            "int x,int y",
            "int x",
            "J0200 invalid record pattern",
        ),
        (
            "record-component",
            "record Cell(String s) {} class Probe {boolean f(Object c){return c instanceof Cell(# v);} }",
            "String",
            "Integer",
            "J0200 incompatible types: java.lang.String cannot be converted to java.lang.Integer",
        ),
        (
            "unnamed",
            "record Cell(int n,int m) {} class Probe {boolean f(Object c){return c instanceof Cell(int a, #);} }",
            "_",
            "int a",
            "J0101 variable a is already defined in this scope",
        ),
        (
            "pattern-cast",
            "class Probe { boolean f(String s){return s instanceof # x;} }",
            "String",
            "Integer",
            "J0200 incompatible types: java.lang.String cannot be converted to java.lang.Integer",
        ),
    ] {
        cases.pair(&format!("patterns/{name}"), template, good, bad, diagnostic);
    }
}

fn exhaustiveness(cases: &mut Corpus) {
    for bits in 0..16 {
        for fallback in [false, true] {
            let mut labels = String::new();
            for (i, name) in ["NORTH", "EAST", "SOUTH", "WEST"].into_iter().enumerate() {
                if bits & (1 << i) != 0 {
                    use std::fmt::Write;
                    write!(labels, "case {name} -> {i};").expect("emit case");
                }
            }
            if fallback {
                labels.push_str("default -> -1;");
            }
            let source = format!(
                "enum Bearing {{NORTH,EAST,SOUTH,WEST}} class Probe {{int key(Bearing b){{return switch(b){{{labels}}};}}}}"
            );
            cases.check(
                format!("exhaustive/{bits}/{fallback}"),
                source,
                bits == 15 || fallback,
            );
        }
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    patterns(cases);
    exhaustiveness(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
