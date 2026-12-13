//! Independent containment, inference, overload and SAM tests.
use super::Corpus;

// A closed, linear hierarchy makes the containment relation explicit. Only
// the Nothing-like null literal is writable through every upper wildcard.
const HEADER: &str = "class Root {} class Branch extends Root {} class Twig extends Branch {}";

fn captures(cases: &mut Corpus) {
    let classes = ["Object", "Root", "Branch", "Twig"];
    let mut args = Vec::new();
    for (level, t) in classes.iter().enumerate() {
        args.push((t.to_string(), level, level));
        args.push((format!("? extends {t}"), level, classes.len()));
        args.push((format!("? super {t}"), 0, level));
    }
    args.push(("?".to_owned(), 0, classes.len()));
    for (a, upper, lower) in &args {
        for (b, high, low) in &args {
            // The interval for ? super Object collapses to Object.
            let allowed = upper >= high && lower <= low;
            cases.check(format!("containment/{a}/{b}"),format!(
                "{HEADER} class Probe {{ java.util.List<{b}> f(java.util.List<{a}> xs) {{ return xs; }} }}"),allowed);
        }
        for (level, t) in classes.iter().enumerate() {
            cases.check(format!("read/{a}/{t}"),format!(
                "{HEADER} class Probe {{ {t} f(java.util.List<{a}> xs) {{ return xs.get(0); }} }}"),level<=*upper);
            cases.check(format!("write/{a}/{t}"),format!(
                "{HEADER} class Probe {{ void f(java.util.List<{a}> xs, {t} value) {{ xs.add(value); }} }}"),level>=*lower);
        }
        cases.check(format!("capture-null/{a}"),format!(
            "{HEADER} class Probe {{ boolean f(java.util.List<{a}> xs) {{ return xs.add(null); }} }}"),true);
    }
}

fn inference(cases: &mut Corpus) {
    for (name, bound) in [
        ("numeric", "Number"),
        ("self", "Comparable<T>"),
        ("intersection", "Number & Comparable<T>"),
    ] {
        for (ty, number, comparable) in [
            ("Number", true, false),
            ("Integer", true, true),
            ("Float", true, true),
            ("String", false, true),
            ("Object", false, false),
        ] {
            let valid = match name {
                "numeric" => number,
                "self" => comparable,
                _ => number && comparable,
            };
            for (mode, body) in [
                ("implicit", "pick(x)".to_owned()),
                ("explicit", format!("Probe.<{ty}>pick(x)")),
                (
                    "method-reference",
                    "((java.util.function.UnaryOperator<VAL>)Probe::pick).apply(x)"
                        .replace("VAL", ty),
                ),
            ] {
                cases.check(format!("bounds/{name}/{mode}/{ty}"),format!("class Probe {{ static <T extends {bound}> T pick(T t) {{return t;}} {ty} f({ty} x) {{return {body};}} }}"),valid);
            }
        }
    }
    for (id, source, good, bad, diagnostic) in [
        (
            "recursive",
            "class Probe<T extends Comparable<T>> { Probe<#> ref; }",
            "String",
            "Object",
            "J0200 type argument java.lang.Object is not within bounds of type-variable T",
        ),
        (
            "owner",
            "class Probe<T> { class Item { T get(){return null;} } # f(Probe<String>.Item i){return i.get();} }",
            "String",
            "Long",
            "J0200 incompatible types: java.lang.String cannot be converted to java.lang.Long",
        ),
        (
            "diamond",
            "class Probe { java.util.List<Long> f(){return new java.util.ArrayList<>(java.util.List.of(#));} }",
            "9L",
            "9",
            "J0201 no suitable constructor found for ArrayList(java.util.List<java.lang.Integer>)",
        ),
        (
            "intersection",
            "class Probe { <T extends Runnable & AutoCloseable> void f(T x) throws Exception { x.#(); } }",
            "close",
            "flush",
            "J0100 cannot find symbol",
        ),
        (
            "inherited",
            "class Base<T> { T id(T t){return t;} } class Probe extends Base<String> { String f(){return id(#);} }",
            r#""s""#,
            "7",
            "J0201 no suitable method found for id(int)",
        ),
        (
            "capture",
            "class Probe { static <T> void mirror(java.util.List<T> xs) {xs.set(0,xs.get(0));} void f(java.util.List<?> xs) { #; } }",
            "mirror(xs)",
            "xs.set(0,xs.get(0))",
            "J0201 no suitable method found for set(int, E)",
        ),
        (
            "array",
            "class Probe { java.util.List<?>[] xs = new java.util.List<#>[1]; }",
            "?",
            "String",
            "J0200 generic array creation",
        ),
        (
            "erasure",
            "class Probe { void f(java.util.List<Integer> n){} void f(# n){} }",
            "java.util.Set<Integer>",
            "java.util.List<String>",
            "J0101 method f is already defined in class Probe",
        ),
        (
            "safe-varargs",
            "class Probe { @SafeVarargs # <T> void add(T... x){} }",
            "final",
            "public",
            "J0203 Invalid SafeVarargs annotation. Instance method add is not final.",
        ),
        (
            "functional",
            "interface Mapper<A,B>{B map(A x);} class Probe { Mapper<String,Integer> m = x -> #; }",
            "x.length()",
            "x",
            "J0200 incompatible types: java.lang.String cannot be converted to java.lang.Integer",
        ),
        (
            "throws",
            "class Probe { static <E extends Exception> void act(E e) throws E { throw e; } void f() throws # {act(new java.io.IOException());} }",
            "java.io.IOException",
            "InterruptedException",
            "J0302 unreported exception java.io.IOException; must be caught or declared to be thrown",
        ),
        (
            "constructor",
            "class Probe { <T extends Number> Probe(T x){} static Probe create(){return new <#> Probe(3);} }",
            "Integer",
            "String",
            "J0201 no suitable constructor found for Probe(int)",
        ),
        (
            "recursive-lambda",
            "class Probe { java.util.function.Function<String,java.util.function.Supplier<Integer>> f = s -> () -> #; }",
            "s.length()",
            "s",
            "J0200 incompatible types: java.lang.String cannot be converted to java.lang.Integer",
        ),
        (
            "overload-null",
            "class Probe { static void send(String s){} static void send(# n){} void f(){send(null);} }",
            "Object",
            "Integer",
            "J0201 reference to send is ambiguous",
        ),
        (
            "overload-arity",
            "class Probe { void send(long x, String... names){} void f(){send(#);} }",
            "1",
            "",
            "J0201 no suitable method found for send()",
        ),
        (
            "checked-ref",
            "class Probe { String read() throws java.io.IOException {return null;} #<String> f = this::read; }",
            "java.util.concurrent.Callable",
            "java.util.function.Supplier",
            "J0302 unreported exception java.io.IOException; must be caught or declared to be thrown",
        ),
        (
            "ref-constructor",
            "class Probe { Probe(int n){} java.util.function.#<Probe> f = Probe::new; }",
            "IntFunction",
            "Supplier",
            "J0201 invalid method reference: cannot find matching method new in Probe",
        ),
        (
            "ref-array",
            "class Probe { java.util.function.IntFunction<#> f = String[]::new; }",
            "String[]",
            "Long[]",
            "J0200 bad return type in array constructor reference",
        ),
        (
            "unbound",
            "class Probe { java.util.function.ToIntFunction<#> f = String::length; }",
            "String",
            "Object",
            "J0201 invalid method reference: cannot find matching method length in java.lang.String",
        ),
        (
            "default-conflict",
            "interface A {default int n(){return 1;}} interface B {default int n(){return 2;}} class Probe implements A,B { # }",
            "public int n(){return A.super.n();}",
            "",
            "J0202 inherits unrelated defaults for n from A and B",
        ),
        (
            "functional-override",
            "@FunctionalInterface interface Op { String act(String s); # } class Probe {}",
            "default int size(){return 1;}",
            "int size();",
            "J0204 Unexpected @FunctionalInterface annotation: Op is not a functional interface",
        ),
    ] {
        cases.pair(&format!("inference/{id}"), source, good, bad, diagnostic);
    }
}

fn overloads(cases: &mut Corpus) {
    for (name, t1, t2, call, want) in [
        ("widen", "long", "Integer", "2", "a"),
        ("boxing", "Integer", "int...", "2", "a"),
        ("unbox", "int", "Number", "Integer.valueOf(3)", "b"),
        ("specific", "Object", "CharSequence", r#""salt""#, "b"),
        ("arrays", "Object[]", "String[]", "null", "b"),
        ("numeric", "float", "double", "5L", "a"),
        ("variable", "Object...", "String...", r#""a","b""#, "b"),
        ("empty", "CharSequence...", "Object...", "", "a"),
        ("fixed", "Object", "String...", r#""rock""#, "a"),
    ] {
        cases.observe(
            format!("overload/{name}"),
            format!(
                r#"class Probe {{
          static String which({t1} a){{return "a";}}
          static String which({t2} b){{return "b";}}
          static String observe(){{return which({call});}}
        }}"#
            ),
            want,
        );
    }
}

fn functional(cases: &mut Corpus) {
    let types = [
        "boolean", "byte", "int", "long", "double", "String", "Integer", "Object",
    ];
    for from in types {
        for to in types {
            let allowed = from == to
                || to == "Object"
                || matches!(
                    (from, to),
                    ("byte" | "Integer", "int" | "long" | "double")
                        | ("int", "long" | "double" | "Integer")
                        | ("long", "double")
                );
            for (form, body) in [
                ("expression", "v->v"),
                ("block", "v->{return v;}"),
                ("argument", "Probe::consume"),
                ("result", "Probe::produce"),
            ] {
                let helper = match form {
                    "argument" => format!("static {to} consume({to} n){{return n;}}"),
                    "result" => format!("static {from} produce({from} n){{return n;}}"),
                    _ => String::new(),
                };
                cases.check(format!("sam/{form}/{from}/{to}"),format!(
                    "interface Transform {{{to} apply({from} x);}} class Probe {{{helper} Transform f={body};}}"),allowed);
            }
        }
    }
}

pub(super) fn generate(cases: &mut Corpus) {
    captures(cases);
    inference(cases);
    overloads(cases);
    functional(cases);
}

#[test]
fn programs() {
    super::verify(generate);
}
