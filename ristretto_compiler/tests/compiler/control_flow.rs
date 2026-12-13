//! Definite assignment, scope, reachability and exception contracts.
use super::Corpus;

fn flow(cases: &mut Corpus) {
    // At a join, only paths that complete normally contribute. Test both
    // definite assignment before a read and definite unassignment before a write.
    let exits = [
        ("skip", ";"),
        ("assign", "n = 4;"),
        ("return", "return 7;"),
        ("throw", "throw new Error();"),
    ];
    for (left, l) in exits {
        for (right, r) in exits {
            for (mode, tail) in [("read", "return n;"), ("write", "n=9; return n;")] {
                let paths = [left, right];
                let reachable = paths.iter().any(|s| matches!(*s, "skip" | "assign"));
                let forbidden = if mode == "read" { "skip" } else { "assign" };
                let valid = reachable && !paths.contains(&forbidden);
                for (kind, branch) in [
                    ("if", format!("if (b) {{ {l} }} else {{ {r} }}")),
                    (
                        "conditional",
                        format!("if (!b && b) {{ {l} }} else {{ {r} }}"),
                    ),
                    (
                        "switch",
                        format!("switch (b ? 1 : 2) {{case 1 -> {{ {l} }} default -> {{ {r} }} }}"),
                    ),
                ] {
                    cases.check(
                        format!("join/{kind}/{mode}/{left}/{right}"),
                        format!(
                            "class Probe {{ int f(boolean b) {{ final int n; {branch} {tail} }} }}"
                        ),
                        valid,
                    );
                }
            }
        }
    }
    for (name, template, good, bad, diagnostic) in [
        (
            "catch-order",
            "class Probe { void f(){ try{} catch(# a){} catch(Exception b){} } }",
            "RuntimeException",
            "Exception",
            "J0302 exception java.lang.Exception has already been caught",
        ),
        (
            "unchecked",
            "class Probe { void f(){throw new #();} }",
            "RuntimeException",
            "Exception",
            "J0302 unreported exception java.lang.Exception; must be caught or declared to be thrown",
        ),
        (
            "multi",
            "class Probe { void f(){try{} catch(IllegalArgumentException | # ex){} } }",
            "IllegalStateException",
            "RuntimeException",
            "J0302 alternatives in a multi-catch statement cannot be related by subclassing",
        ),
        (
            "rethrow",
            "class Probe { void f() throws java.io.IOException {try{ throw new java.io.IOException(); }catch(Exception e){# throw e;}} }",
            "",
            "e=new Exception();",
            "J0302 unreported exception java.lang.Exception; must be caught or declared to be thrown",
        ),
        (
            "resource-close",
            "class Probe { void f(AutoCloseable c) throws # {try(c){}} }",
            "Exception",
            "RuntimeException",
            "J0302 unreported exception java.lang.Exception; must be caught or declared to be thrown",
        ),
        (
            "resource-type",
            "class Probe { void f() throws Exception { try(# c=null){} } }",
            "AutoCloseable",
            "Object",
            "J0200 incompatible types: try-with-resources not applicable to variable type java.lang.Object",
        ),
        (
            "resource-final",
            "class Probe { void f(AutoCloseable c) throws Exception {# try(c){} } }",
            "",
            "c=null;",
            "J0300 variable c used as a try-with-resources resource neither final nor effectively final",
        ),
        (
            "finally",
            "class Probe { int f(){try { } finally { # } } }",
            "return 1;",
            "",
            "J0301 missing return statement",
        ),
        (
            "finally-assign",
            "class Probe { int f(){int v; try{ }finally{ # } return v;} }",
            "v=2;",
            "",
            "J0300 variable v might not have been initialized",
        ),
        (
            "loop",
            "class Probe { int f(boolean b){int n; # return n;} }",
            "do {n=3;} while(b);",
            "while(b){n=3;}",
            "J0300 variable n might not have been initialized",
        ),
        (
            "endless",
            "class Probe { int f(boolean b){while(true){#}} }",
            "if(b)return 2;",
            "if(b)break;",
            "J0301 missing return statement",
        ),
        (
            "reachable",
            "class Probe { void f(){ # int count=1; } }",
            "if(false)return;",
            "return;",
            "J0301 unreachable statement",
        ),
        (
            "label",
            "class Probe { void f(){ outer: { # outer; } } }",
            "break",
            "continue",
            "J0300 not a loop label: outer",
        ),
        (
            "return",
            "class Probe { int f(boolean b){if(b)return 1; #} }",
            "else return 2;",
            "",
            "J0301 missing return statement",
        ),
        (
            "break",
            "class Probe { void f(){while(true){break #;}} }",
            "",
            "absent",
            "J0100 undefined label: absent",
        ),
        (
            "blank-field",
            "class Probe { final int n; Probe(boolean b){ if(b)n=1; #} }",
            "else n=3;",
            "",
            "J0300 variable n might not have been initialized",
        ),
        (
            "blank-static",
            "class Probe { static final int n; static { # } }",
            "n=1;",
            "",
            "J0300 variable n might not have been initialized",
        ),
        (
            "capture",
            "class Probe { Runnable f(int n){# return ()->System.out.println(n);} }",
            "",
            "n++;",
            "J0300 local variables referenced from a lambda expression must be final or effectively final",
        ),
        (
            "lambda-return",
            "class Probe { java.util.function.IntUnaryOperator op = n -> { if(n>0)return n; # }; }",
            "return -n;",
            "",
            "J0301 missing return statement",
        ),
        (
            "lambda-throws",
            "class Probe { Runnable r = () -> {throw new #();}; }",
            "Error",
            "java.io.IOException",
            "J0302 unreported exception java.io.IOException; must be caught or declared to be thrown",
        ),
        (
            "short-circuit",
            "class Probe { boolean f(Object o){return o instanceof String s # s.isEmpty();} }",
            "&&",
            "||",
            "J0100 cannot find symbol",
        ),
        (
            "negative-test",
            "class Probe { String f(Object o){if(#(o instanceof String s))return null; return s;} }",
            "!",
            "",
            "J0100 cannot find symbol",
        ),
        (
            "ternary-scope",
            "class Probe { int f(Object o){return o instanceof String s ? #;} }",
            "s.length():0",
            "0:s.length()",
            "J0100 cannot find symbol",
        ),
        (
            "while-scope",
            "class Probe { void f(Object o){while(o instanceof String s){ # break;} } }",
            "s.length();",
            "t.length();",
            "J0100 cannot find symbol",
        ),
        (
            "pattern-final",
            "class Probe { void f(Object o){if(o instanceof # String s){s=null;}} }",
            "",
            "final",
            "J0300 cannot assign a value to final variable s",
        ),
    ] {
        cases.pair(&format!("flow/{name}"), template, good, bad, diagnostic);
    }
}

fn exception_contracts(cases: &mut Corpus) {
    let hierarchy = [
        ("Exception", 0),
        ("java.io.IOException", 1),
        ("java.io.EOFException", 2),
        ("RuntimeException", 3),
        ("Error", 4),
    ];
    for (thrown, child) in hierarchy {
        for (declared, parent) in hierarchy {
            let legal = child >= 3 || parent <= child;
            for (context, source) in [
                (
                    "method",
                    format!(
                        "class Probe {{ void work() throws {thrown} {{}} void use() throws {declared} {{work();}} }}"
                    ),
                ),
                (
                    "override",
                    format!(
                        "interface Port {{void work() throws {declared};}} class Probe implements Port {{public void work() throws {thrown} {{}}}}"
                    ),
                ),
                (
                    "constructor",
                    format!(
                        "class Base {{Base() throws {thrown} {{}}}} class Probe extends Base {{Probe() throws {declared} {{super();}}}}"
                    ),
                ),
                (
                    "lambda",
                    format!(
                        "interface Job {{void run() throws {declared};}} class Probe {{Job j=()->{{throw new {thrown}();}};}}"
                    ),
                ),
                (
                    "reference",
                    format!(
                        "interface Job {{void run() throws {declared};}} class Probe {{void task() throws {thrown} {{}} Job j=this::task;}}"
                    ),
                ),
                (
                    "close",
                    format!(
                        "class Stream implements AutoCloseable {{public void close() throws {thrown} {{}}}} class Probe {{void work() throws {declared} {{try(Stream s=new Stream()){{}}}}}}"
                    ),
                ),
            ] {
                cases.check(
                    format!("throws/{context}/{thrown}/{declared}"),
                    source,
                    legal,
                );
            }
        }
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    flow(cases);
    exception_contracts(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
