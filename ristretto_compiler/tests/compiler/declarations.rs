//! Modifiers, inheritance and declaration constraints.
use super::Corpus;

pub(super) fn generate(cases: &mut Corpus) {
    for (kind, decl, legal) in [
        (
            "class",
            "~ class Probe {}",
            "public abstract final strictfp",
        ),
        (
            "field",
            "class Probe { ~ int count=2; }",
            "public private protected static final transient volatile",
        ),
        (
            "method",
            "class Probe { ~ void send(){} }",
            "public private protected static final synchronized strictfp",
        ),
        (
            "constructor",
            "class Probe { ~ Probe(){} }",
            "public private protected",
        ),
        (
            "parameter",
            "class Probe { void send(~ int count){} }",
            "final",
        ),
        (
            "local",
            "class Probe { void send(){ ~ int count=0; } }",
            "final",
        ),
        (
            "member",
            "class Probe { ~ class Nested {} }",
            "public private protected static final abstract strictfp",
        ),
        (
            "interface",
            "interface Probe { ~ int N=1; }",
            "public static final",
        ),
    ] {
        for modifier in [
            "public",
            "protected",
            "private",
            "abstract",
            "static",
            "final",
            "synchronized",
            "volatile",
            "transient",
            "native",
            "strictfp",
            "default",
        ] {
            cases.check(
                format!("modifiers/{kind}/{modifier}"),
                decl.replace('~', modifier),
                legal.split_whitespace().any(|word| word == modifier),
            );
        }
    }
    for (name, template, good, bad, diagnostic) in [
        (
            "self-cycle",
            "class Probe extends # {}",
            "Object",
            "Probe",
            "J0103 cyclic inheritance involving Probe",
        ),
        (
            "mutual-cycle",
            "class A extends # {} class Probe extends A {}",
            "Object",
            "Probe",
            "J0103 cyclic inheritance involving A || J0103 cyclic inheritance involving Probe",
        ),
        (
            "interface-cycle",
            "interface A extends # {} interface Probe extends A {}",
            "Runnable",
            "Probe",
            "J0103 cyclic inheritance involving A || J0103 cyclic inheritance involving Probe",
        ),
        (
            "final-base",
            "# class A {} class Probe extends A {}",
            "abstract",
            "final",
            "J0204 cannot inherit from final A",
        ),
        (
            "final-method",
            "class A { # void f(){} } class Probe extends A { void f(){} }",
            "synchronized",
            "final",
            "J0202 f in Probe cannot override f in A: overridden method is final",
        ),
        (
            "covariant",
            "class A { Number get(){return null;} } class Probe extends A { # get(){return null;} }",
            "Integer",
            "String",
            "J0202 get in Probe cannot override get in A: return type java.lang.String is not compatible with java.lang.Number",
        ),
        (
            "visibility",
            "class A { public void f(){} } class Probe extends A { # void f(){} }",
            "public",
            "protected",
            "J0202 f in Probe cannot override f in A: attempting to assign weaker access privileges",
        ),
        (
            "static",
            "class A { static int f(){return 1;} } class Probe extends A { # int f(){return 2;} }",
            "static",
            "",
            "J0202 f in Probe cannot override f in A: overridden method is static",
        ),
        (
            "exception",
            "class A { void f() throws java.io.IOException {} } class Probe extends A { void f() throws # {} }",
            "java.io.EOFException",
            "Exception",
            "J0202 f cannot override f in A: overridden method does not throw java.lang.Exception",
        ),
        (
            "implementation",
            "interface Port { void put(); } class Probe implements Port { # void put(){} }",
            "public",
            "protected",
            "J0202 put in Probe cannot override put in Port: attempting to assign weaker access privileges",
        ),
        (
            "abstract",
            "# class Probe { abstract int next(); }",
            "abstract",
            "final",
            "J0203 abstract method in a non-abstract class",
        ),
        (
            "volatile",
            "class Probe { # volatile int n=1; }",
            "transient",
            "final",
            "J0203 illegal combination of field modifiers",
        ),
        (
            "native",
            "class Probe { native void ping()# }",
            ";",
            "{}",
            "J0203 native methods cannot have a body",
        ),
        (
            "override",
            "class Probe { @Override public String #(){return null;} }",
            "toString",
            "display",
            "J0231 method does not override or implement a method from a supertype",
        ),
        (
            "inner",
            "class Probe { class Item {} static Item make(Probe p){return #;} }",
            "p.new Item()",
            "new Item()",
            "J0102 an enclosing instance that contains Probe.Item is required",
        ),
        (
            "super",
            "class Parent { Parent(String note){} } class Probe extends Parent { Probe(){super(#);} }",
            r#""x""#,
            "",
            "J0220 cannot apply `Parent()` to any overload",
        ),
        (
            "this-cycle",
            "class Probe { Probe(){this(2);} Probe(int n){#} }",
            "super();",
            "this();",
            "J0102 recursive constructor invocation",
        ),
        (
            "early",
            "class Base { Base(int x){} } class Probe extends Base { int x; Probe(int k){ int n=#; super(n); } }",
            "k",
            "this.x",
            "J0102 cannot access instance field before superclass construction || J0102 no enclosing instance is available in this context",
        ),
        (
            "sealed",
            "sealed interface Base permits Probe {} # class Probe implements Base {}",
            "non-sealed",
            "",
            "J0204 sealed, non-sealed or final modifiers expected on subtype Probe of sealed type Base",
        ),
        (
            "permitted",
            "sealed interface Base permits One {} final class One implements Base {} final class Probe # {}",
            "",
            "implements Base",
            "J0204 class Probe is not allowed to extend sealed class: Base",
        ),
        (
            "enum",
            "enum Probe { BEFORE, AFTER; # Probe(){} }",
            "private",
            "protected",
            "J0203 modifier protected not allowed here",
        ),
        (
            "component",
            "record Probe(int x) { public # x(){return x;} }",
            "int",
            "long",
            "J0203 invalid accessor method in record Probe",
        ),
        (
            "canonical",
            "record Probe(int x) { Probe(int #){this.x=0;} }",
            "x",
            "value",
            "J0203 invalid canonical constructor in record Probe",
        ),
        (
            "record-field",
            "record Probe(int x) { # int extra=1; }",
            "static",
            "",
            "J0203 field declaration must be static in a record",
        ),
        (
            "local-static",
            "class Probe { static class Box { int n; } # int copy(){return this.hashCode();} }",
            "final",
            "static",
            "J0102 non-static variable this cannot be referenced from a static context",
        ),
        (
            "forward",
            "class Probe { int a=#; int b=5; }",
            "this.b",
            "b",
            "J0100 illegal forward reference",
        ),
        (
            "duplicate",
            "class Probe { int a; long #; }",
            "b",
            "a",
            "J0101 variable a is already defined in class Probe",
        ),
        (
            "scope",
            "class Probe { int f(int x){ { int #=1; } return x; } }",
            "y",
            "x",
            "J0101 variable x is already defined in this scope",
        ),
        (
            "ambiguous-import",
            "import java.util.*; import java.sql.*; class Probe { # d; }",
            "java.util.Date",
            "Date",
            "J0114 reference to Date is ambiguous",
        ),
        (
            "static-import",
            "import static java.lang.Math.#; class Probe { double x=PI; }",
            "PI",
            "E",
            "J0111 cannot resolve symbol `PI`",
        ),
        (
            "shadow",
            "class Probe { int x; void f(){int x=1; #=2;} }",
            "this.x",
            "this.y",
            "J0111 cannot resolve field `y` in `Probe`",
        ),
    ] {
        cases.pair(
            &format!("declaration/{name}"),
            template,
            good,
            bad,
            diagnostic,
        );
    }
}

#[test]
fn programs() {
    super::verify(generate);
}
