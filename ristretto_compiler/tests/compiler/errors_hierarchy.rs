//! Override, modifier combination, and class/sealed/functional-interface hierarchy error tests
//! (`J0202` `OVERRIDE`, `J0203` `MODIFIER`, `J0204` `HIERARCHY`) with complete exact multi-line
//! verification of BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::assert_error_exact;
use indoc::indoc;

// ---------------------------------------------------------------------------
// J0203 — MODIFIER
// ---------------------------------------------------------------------------

#[test]
fn modifier_illegal_combinations() {
    assert_error_exact(
        "BadMods.java",
        indoc! {"
            abstract final class AbsFin {}
            sealed final class SealFin {}
            sealed non-sealed class SealNonSeal {}
        "},
        indoc! {"
            BadMods.java:1: error: illegal combination of modifiers: abstract and final
            abstract final class AbsFin {}
                                 ^
            BadMods.java:2: error: illegal combination of modifiers: sealed and final
            sealed final class SealFin {}
                               ^
            BadMods.java:3: error: illegal combination of modifiers: sealed and non-sealed
            sealed non-sealed class SealNonSeal {}
                                    ^
            3 errors
        "},
        indoc! {"
            error[J0203]: illegal combination of modifiers: abstract and final
             --> BadMods.java:1:22
              |
            1 | abstract final class AbsFin {}
              |                      ^^^^^^
              |
              = help: remove either `abstract` or `final`; an abstract class must be subclassable

            error[J0203]: illegal combination of modifiers: sealed and final
             --> BadMods.java:2:20
              |
            2 | sealed final class SealFin {}
              |                    ^^^^^^^
              |
              = help: remove either `sealed` or `final`; use `final` to forbid all subclasses or `sealed` with `permits`

            error[J0203]: illegal combination of modifiers: sealed and non-sealed
             --> BadMods.java:3:25
              |
            3 | sealed non-sealed class SealNonSeal {}
              |                         ^^^^^^^^^^^
              |
              = help: choose either `sealed` (restricting subtypes) or `non-sealed` (re-opening the hierarchy)

            error: aborting due to 3 previous errors
        "},
    );
}

// ---------------------------------------------------------------------------
// J0204 — HIERARCHY
// ---------------------------------------------------------------------------

#[test]
fn hierarchy_extend_interface_final_enum_and_implement_class() {
    assert_error_exact(
        "BadSuper.java",
        indoc! {"
            enum Color { RED }
            class ExtIface extends Runnable {}
            class ExtFinal extends String {}
            class ExtEnum extends Color {}
            class ImplClass implements String {}
        "},
        indoc! {"
            BadSuper.java:2: error: ExtIface is not abstract and does not override abstract method run() in java.lang.Runnable
            class ExtIface extends Runnable {}
                  ^
            BadSuper.java:2: error: no interface expected here: Runnable
            class ExtIface extends Runnable {}
                  ^
            BadSuper.java:3: error: cannot inherit from final String
            class ExtFinal extends String {}
                  ^
            BadSuper.java:4: error: cannot inherit from final Color
            class ExtEnum extends Color {}
                  ^
            BadSuper.java:4: error: classes cannot directly extend java.lang.Enum or an enum type
            class ExtEnum extends Color {}
                  ^
            BadSuper.java:5: error: interface expected here: String
            class ImplClass implements String {}
                  ^
            6 errors
        "},
        indoc! {"
            error[J0230]: ExtIface is not abstract and does not override abstract method run() in java.lang.Runnable
             --> BadSuper.java:2:7
              |
            2 | class ExtIface extends Runnable {}
              |       ^^^^^^^^
              |
              = help: implement `run()` in `ExtIface`, or declare `ExtIface` as `abstract`
              | +     @Override
              | +     public void run() {
              | +         throw new UnsupportedOperationException();
              | +     }

            error[J0204]: no interface expected here: Runnable
             --> BadSuper.java:2:7
              |
            2 | class ExtIface extends Runnable {}
              |       ^^^^^^^^
              |
              = help: use `implements Runnable` instead of `extends Runnable`

            error[J0204]: cannot inherit from final String
             --> BadSuper.java:3:7
              |
            3 | class ExtFinal extends String {}
              |       ^^^^^^^^
              |
              = help: remove `final` from `String` or use composition instead of inheritance

            error[J0204]: cannot inherit from final Color
             --> BadSuper.java:4:7
              |
            4 | class ExtEnum extends Color {}
              |       ^^^^^^^
             ::: BadSuper.java:1:6
              |
            1 | enum Color { RED }
              |      ----- enum `Color` declared here
              |
              = help: `enum` types are implicitly `final` and cannot be subclassed

            error[J0204]: classes cannot directly extend java.lang.Enum or an enum type
             --> BadSuper.java:4:7
              |
            4 | class ExtEnum extends Color {}
              |       ^^^^^^^
              |
              = help: declare an `enum` instead of extending `java.lang.Enum`

            error[J0204]: interface expected here: String
             --> BadSuper.java:5:7
              |
            5 | class ImplClass implements String {}
              |       ^^^^^^^^^
              |
              = help: `String` is a class, not an interface; use `extends String` instead of `implements`

            error: aborting due to 6 previous errors
        "},
    );
}

#[test]
fn hierarchy_sealed_unpermitted_missing_modifier_and_invalid_permits() {
    assert_error_exact(
        "BadSealed.java",
        indoc! {"
            sealed class Base permits Good, Unrelated {}
            class Good extends Base {}
            final class Intruder extends Base {}
            final class Unrelated {}
        "},
        indoc! {"
            BadSealed.java:1: error: invalid permits clause: Unrelated must directly extend Base
            sealed class Base permits Good, Unrelated {}
                         ^
            BadSealed.java:2: error: sealed, non-sealed or final modifiers expected on subtype Good of sealed type Base
            class Good extends Base {}
                  ^
            BadSealed.java:3: error: class Intruder is not allowed to extend sealed class: Base
            final class Intruder extends Base {}
                        ^
            3 errors
        "},
        indoc! {"
            error[J0204]: invalid permits clause: Unrelated must directly extend Base
             --> BadSealed.java:1:14
              |
            1 | sealed class Base permits Good, Unrelated {}
              |              ^^^^
             ::: BadSealed.java:4:13
              |
            4 | final class Unrelated {}
              |             --------- `Unrelated` declared here
              |
              = help: have `Unrelated` directly extend/implement `Base`, or remove it from `permits`

            error[J0204]: sealed, non-sealed or final modifiers expected on subtype Good of sealed type Base
             --> BadSealed.java:2:7
              |
            2 | class Good extends Base {}
              |       ^^^^
              |
              = help: add `final`, `sealed`, or `non-sealed` to `Good`

            error[J0204]: class Intruder is not allowed to extend sealed class: Base
             --> BadSealed.java:3:13
              |
            3 | final class Intruder extends Base {}
              |             ^^^^^^^^
             ::: BadSealed.java:1:14
              |
            1 | sealed class Base permits Good, Unrelated {}
              |              ---- sealed type `Base` declared here
              |
              = help: add `Intruder` to the `permits` clause of `Base`

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn hierarchy_functional_interface_violations() {
    assert_error_exact(
        "BadFI.java",
        indoc! {"
            @FunctionalInterface
            interface EmptyFI {}
            @FunctionalInterface
            interface TwoFI {
                void a();
                void b();
            }
        "},
        indoc! {"
            BadFI.java:2: error: Unexpected @FunctionalInterface annotation: EmptyFI is not a functional interface
            interface EmptyFI {}
                      ^
            BadFI.java:4: error: Unexpected @FunctionalInterface annotation: TwoFI is not a functional interface
            interface TwoFI {
                      ^
            2 errors
        "},
        indoc! {"
            error[J0204]: Unexpected @FunctionalInterface annotation: EmptyFI is not a functional interface
             --> BadFI.java:2:11
              |
            2 | interface EmptyFI {}
              |           ^^^^^^^
              |
              = help: a `@FunctionalInterface` must be an interface with exactly one abstract method; adjust its abstract methods or remove `@FunctionalInterface`

            error[J0204]: Unexpected @FunctionalInterface annotation: TwoFI is not a functional interface
             --> BadFI.java:4:11
              |
            4 | interface TwoFI {
              |           ^^^^^
              |
              = help: a `@FunctionalInterface` must be an interface with exactly one abstract method; adjust its abstract methods or remove `@FunctionalInterface`

            error: aborting due to 2 previous errors
        "},
    );
}

// ---------------------------------------------------------------------------
// J0202 — OVERRIDE
// ---------------------------------------------------------------------------

#[test]
fn override_static_final_access_and_return_type_errors() {
    assert_error_exact(
        "BadOverride.java",
        indoc! {r#"
            class Base {
                void inst() {}
                static void stat() {}
                final void fin() {}
                public void pub() {}
                int ret() { return 1; }
            }
            class Sub extends Base {
                static void inst() {}
                void stat() {}
                void fin() {}
                protected void pub() {}
                String ret() { return ""; }
            }
        "#},
        indoc! {r#"
            BadOverride.java:9: error: inst in Sub cannot override inst in Base: overriding method is static
                static void inst() {}
                            ^
            BadOverride.java:10: error: stat in Sub cannot override stat in Base: overridden method is static
                void stat() {}
                     ^
            BadOverride.java:11: error: fin in Sub cannot override fin in Base: overridden method is final
                void fin() {}
                     ^
            BadOverride.java:12: error: pub in Sub cannot override pub in Base: attempting to assign weaker access privileges
                protected void pub() {}
                               ^
            BadOverride.java:13: error: ret in Sub cannot override ret in Base: return type java.lang.String is not compatible with int
                String ret() { return ""; }
                       ^
            5 errors
        "#},
        indoc! {r#"
            error[J0202]: inst in Sub cannot override inst in Base: overriding method is static
             --> BadOverride.java:9:17
              |
            9 |     static void inst() {}
              |                 ^^^^
             ::: BadOverride.java:2:10
              |
            2 |     void inst() {}
              |          ---- overridden instance method declared here
              |
              = help: remove `static` from `inst` to override the instance method, or rename it

            error[J0202]: stat in Sub cannot override stat in Base: overridden method is static
              --> BadOverride.java:10:10
               |
            10 |     void stat() {}
               |          ^^^^
              ::: BadOverride.java:3:17
               |
             3 |     static void stat() {}
               |                 ---- static method declared here
               |
               = help: declare `stat` as `static` to hide `Base.stat`, or rename it

            error[J0202]: fin in Sub cannot override fin in Base: overridden method is final
              --> BadOverride.java:11:10
               |
            11 |     void fin() {}
               |          ^^^
              ::: BadOverride.java:4:16
               |
             4 |     final void fin() {}
               |                --- overridden `final` method declared here
               |
               = help: remove `final` from `Base.fin` or rename this method

            error[J0202]: pub in Sub cannot override pub in Base: attempting to assign weaker access privileges
              --> BadOverride.java:12:20
               |
            12 |     protected void pub() {}
               |                    ^^^
              ::: BadOverride.java:5:17
               |
             5 |     public void pub() {}
               |                 --- overridden method is `public` here
               |
               = help: give `pub` at least `public` visibility

            error[J0202]: ret in Sub cannot override ret in Base: return type java.lang.String is not compatible with int
              --> BadOverride.java:13:12
               |
            13 |     String ret() { return ""; }
               |            ^^^
              ::: BadOverride.java:6:9
               |
             6 |     int ret() { return 1; }
               |         --- overridden method returns `int` here
               |
               = help: change the return type to `int` or a compatible subtype

            error: aborting due to 5 previous errors
        "#},
    );
}

#[test]
fn hierarchy_extend_record_and_sealed_interface_violations() {
    assert_error_exact(
        "SealedIfaceBad.java",
        indoc! {"
            record Point(int x) {}
            class ExtRec extends Point {}
            sealed interface Shape permits Circle, Ghost {}
            class Circle implements Shape {}
            final class Square implements Shape {}
            final class Ghost {}
        "},
        indoc! {"
            SealedIfaceBad.java:2: error: cannot inherit from final Point
            class ExtRec extends Point {}
                  ^
            SealedIfaceBad.java:3: error: invalid permits clause: Ghost must directly extend Shape
            sealed interface Shape permits Circle, Ghost {}
                             ^
            SealedIfaceBad.java:4: error: sealed, non-sealed or final modifiers expected on subtype Circle of sealed type Shape
            class Circle implements Shape {}
                  ^
            SealedIfaceBad.java:5: error: class Square is not allowed to extend sealed class: Shape
            final class Square implements Shape {}
                        ^
            4 errors
        "},
        indoc! {"
            error[J0204]: cannot inherit from final Point
             --> SealedIfaceBad.java:2:7
              |
            2 | class ExtRec extends Point {}
              |       ^^^^^^
             ::: SealedIfaceBad.java:1:8
              |
            1 | record Point(int x) {}
              |        ----- record `Point` declared here
              |
              = help: `record` classes are implicitly `final` and cannot be subclassed

            error[J0204]: invalid permits clause: Ghost must directly extend Shape
             --> SealedIfaceBad.java:3:18
              |
            3 | sealed interface Shape permits Circle, Ghost {}
              |                  ^^^^^
             ::: SealedIfaceBad.java:6:13
              |
            6 | final class Ghost {}
              |             ----- `Ghost` declared here
              |
              = help: have `Ghost` directly extend/implement `Shape`, or remove it from `permits`

            error[J0204]: sealed, non-sealed or final modifiers expected on subtype Circle of sealed type Shape
             --> SealedIfaceBad.java:4:7
              |
            4 | class Circle implements Shape {}
              |       ^^^^^^
              |
              = help: add `final`, `sealed`, or `non-sealed` to `Circle`

            error[J0204]: class Square is not allowed to extend sealed class: Shape
             --> SealedIfaceBad.java:5:13
              |
            5 | final class Square implements Shape {}
              |             ^^^^^^
             ::: SealedIfaceBad.java:3:18
              |
            3 | sealed interface Shape permits Circle, Ghost {}
              |                  ----- sealed type `Shape` declared here
              |
              = help: add `Square` to the `permits` clause of `Shape`

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn override_unimplemented_abstract_methods() {
    assert_error_exact(
        "UnimplAbs.java",
        indoc! {"
            abstract class AbsBase {
                abstract void mustImpl();
            }
            class Concrete extends AbsBase {}
            class BadRunnable implements Runnable {}
        "},
        indoc! {"
            UnimplAbs.java:4: error: Concrete is not abstract and does not override abstract method mustImpl() in AbsBase
            class Concrete extends AbsBase {}
                  ^
            UnimplAbs.java:5: error: BadRunnable is not abstract and does not override abstract method run() in java.lang.Runnable
            class BadRunnable implements Runnable {}
                  ^
            2 errors
        "},
        indoc! {"
            error[J0230]: Concrete is not abstract and does not override abstract method mustImpl() in AbsBase
             --> UnimplAbs.java:4:7
              |
            4 | class Concrete extends AbsBase {}
              |       ^^^^^^^^
             ::: UnimplAbs.java:2:19
              |
            2 |     abstract void mustImpl();
              |                   -------- abstract method `mustImpl` declared here
              |
              = help: implement `mustImpl()` in `Concrete`, or declare `Concrete` as `abstract`
              | +     @Override
              | +     void mustImpl() {
              | +         throw new UnsupportedOperationException();
              | +     }

            error[J0230]: BadRunnable is not abstract and does not override abstract method run() in java.lang.Runnable
             --> UnimplAbs.java:5:7
              |
            5 | class BadRunnable implements Runnable {}
              |       ^^^^^^^^^^^
              |
              = help: implement `run()` in `BadRunnable`, or declare `BadRunnable` as `abstract`
              | +     @Override
              | +     public void run() {
              | +         throw new UnsupportedOperationException();
              | +     }

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn hierarchy_direct_extend_java_lang_enum_and_interface_extends_class() {
    assert_error_exact(
        "BadEnumIfaceExt.java",
        indoc! {"
            abstract class DirectEnum extends java.lang.Enum {}
            interface IfaceExtClass extends String {}
        "},
        indoc! {"
            BadEnumIfaceExt.java:1: error: classes cannot directly extend java.lang.Enum or an enum type
            abstract class DirectEnum extends java.lang.Enum {}
                           ^
            BadEnumIfaceExt.java:2: error: interface expected here: String
            interface IfaceExtClass extends String {}
                      ^
            2 errors
        "},
        indoc! {"
            error[J0204]: classes cannot directly extend java.lang.Enum or an enum type
             --> BadEnumIfaceExt.java:1:16
              |
            1 | abstract class DirectEnum extends java.lang.Enum {}
              |                ^^^^^^^^^^
              |
              = help: declare an `enum` instead of extending `java.lang.Enum`

            error[J0204]: interface expected here: String
             --> BadEnumIfaceExt.java:2:11
              |
            2 | interface IfaceExtClass extends String {}
              |           ^^^^^^^^^^^^^
              |
              = help: an interface can only extend other interfaces; `String` is a class

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn hierarchy_weaker_access_all_visibility_transitions() {
    assert_error_exact(
        "WeakerAccess.java",
        indoc! {"
            class Base {
                public void pub1() {}
                public void pub2() {}
                protected void prot1() {}
                protected void prot2() {}
            }
            class Sub extends Base {
                void pub1() {}
                private void pub2() {}
                void prot1() {}
                private void prot2() {}
            }
        "},
        indoc! {"
            WeakerAccess.java:8: error: pub1 in Sub cannot override pub1 in Base: attempting to assign weaker access privileges
                void pub1() {}
                     ^
            WeakerAccess.java:9: error: pub2 in Sub cannot override pub2 in Base: attempting to assign weaker access privileges
                private void pub2() {}
                             ^
            WeakerAccess.java:10: error: prot1 in Sub cannot override prot1 in Base: attempting to assign weaker access privileges
                void prot1() {}
                     ^
            WeakerAccess.java:11: error: prot2 in Sub cannot override prot2 in Base: attempting to assign weaker access privileges
                private void prot2() {}
                             ^
            4 errors
        "},
        indoc! {"
            error[J0202]: pub1 in Sub cannot override pub1 in Base: attempting to assign weaker access privileges
             --> WeakerAccess.java:8:10
              |
            8 |     void pub1() {}
              |          ^^^^
             ::: WeakerAccess.java:2:17
              |
            2 |     public void pub1() {}
              |                 ---- overridden method is `public` here
              |
              = help: give `pub1` at least `public` visibility

            error[J0202]: pub2 in Sub cannot override pub2 in Base: attempting to assign weaker access privileges
             --> WeakerAccess.java:9:18
              |
            9 |     private void pub2() {}
              |                  ^^^^
             ::: WeakerAccess.java:3:17
              |
            3 |     public void pub2() {}
              |                 ---- overridden method is `public` here
              |
              = help: give `pub2` at least `public` visibility

            error[J0202]: prot1 in Sub cannot override prot1 in Base: attempting to assign weaker access privileges
              --> WeakerAccess.java:10:10
               |
            10 |     void prot1() {}
               |          ^^^^^
              ::: WeakerAccess.java:4:20
               |
             4 |     protected void prot1() {}
               |                    ----- overridden method is `protected` here
               |
               = help: give `prot1` at least `protected` visibility

            error[J0202]: prot2 in Sub cannot override prot2 in Base: attempting to assign weaker access privileges
              --> WeakerAccess.java:11:18
               |
            11 |     private void prot2() {}
               |                  ^^^^^
              ::: WeakerAccess.java:5:20
               |
             5 |     protected void prot2() {}
               |                    ----- overridden method is `protected` here
               |
               = help: give `prot2` at least `protected` visibility

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn hierarchy_incompatible_return_types_primitives_and_refs() {
    assert_error_exact(
        "BadRetOverride.java",
        indoc! {r#"
            class Base {
                int a() { return 1; }
                Number b() { return 1; }
                void c() {}
                Object d() { return null; }
            }
            class Sub extends Base {
                long a() { return 1L; }
                String b() { return ""; }
                int c() { return 1; }
                int d() { return 1; }
            }
        "#},
        indoc! {r#"
            BadRetOverride.java:8: error: a in Sub cannot override a in Base: return type long is not compatible with int
                long a() { return 1L; }
                     ^
            BadRetOverride.java:9: error: b in Sub cannot override b in Base: return type java.lang.String is not compatible with java.lang.Number
                String b() { return ""; }
                       ^
            BadRetOverride.java:10: error: c in Sub cannot override c in Base: return type int is not compatible with void
                int c() { return 1; }
                    ^
            BadRetOverride.java:11: error: d in Sub cannot override d in Base: return type int is not compatible with java.lang.Object
                int d() { return 1; }
                    ^
            4 errors
        "#},
        indoc! {r#"
            error[J0202]: a in Sub cannot override a in Base: return type long is not compatible with int
             --> BadRetOverride.java:8:10
              |
            8 |     long a() { return 1L; }
              |          ^
             ::: BadRetOverride.java:2:9
              |
            2 |     int a() { return 1; }
              |         - overridden method returns `int` here
              |
              = help: change the return type to `int` or a compatible subtype

            error[J0202]: b in Sub cannot override b in Base: return type java.lang.String is not compatible with java.lang.Number
             --> BadRetOverride.java:9:12
              |
            9 |     String b() { return ""; }
              |            ^
             ::: BadRetOverride.java:3:12
              |
            3 |     Number b() { return 1; }
              |            - overridden method returns `java.lang.Number` here
              |
              = help: change the return type to `java.lang.Number` or a compatible subtype

            error[J0202]: c in Sub cannot override c in Base: return type int is not compatible with void
              --> BadRetOverride.java:10:9
               |
            10 |     int c() { return 1; }
               |         ^
              ::: BadRetOverride.java:4:10
               |
             4 |     void c() {}
               |          - overridden method returns `void` here
               |
               = help: change the return type to `void` or a compatible subtype

            error[J0202]: d in Sub cannot override d in Base: return type int is not compatible with java.lang.Object
              --> BadRetOverride.java:11:9
               |
            11 |     int d() { return 1; }
               |         ^
              ::: BadRetOverride.java:5:12
               |
             5 |     Object d() { return null; }
               |            - overridden method returns `java.lang.Object` here
               |
               = help: change the return type to `java.lang.Object` or a compatible subtype

            error: aborting due to 4 previous errors
        "#},
    );
}

#[test]
fn hierarchy_transitive_unimplemented_abstract_and_generic_interface() {
    assert_error_exact(
        "TransitiveAbs.java",
        indoc! {"
            interface A {
                void first();
            }
            interface B extends A {
                void second();
            }
            class ImplB implements B {}
            class BadComp implements Comparable<String> {}
        "},
        indoc! {"
            TransitiveAbs.java:7: error: ImplB is not abstract and does not override abstract method first() in A
            class ImplB implements B {}
                  ^
            TransitiveAbs.java:7: error: ImplB is not abstract and does not override abstract method second() in B
            class ImplB implements B {}
                  ^
            TransitiveAbs.java:8: error: BadComp is not abstract and does not override abstract method compareTo(java.lang.String) in java.lang.Comparable
            class BadComp implements Comparable<String> {}
                  ^
            3 errors
        "},
        indoc! {"
            error[J0230]: ImplB is not abstract and does not override abstract method first() in A
             --> TransitiveAbs.java:7:7
              |
            7 | class ImplB implements B {}
              |       ^^^^^
             ::: TransitiveAbs.java:2:10
              |
            2 |     void first();
              |          ----- abstract method `first` declared here
              |
              = help: implement `first()` in `ImplB`, or declare `ImplB` as `abstract`
              | +     @Override
              | +     public void first() {
              | +         throw new UnsupportedOperationException();
              | +     }

            error[J0230]: ImplB is not abstract and does not override abstract method second() in B
             --> TransitiveAbs.java:7:7
              |
            7 | class ImplB implements B {}
              |       ^^^^^
             ::: TransitiveAbs.java:5:10
              |
            5 |     void second();
              |          ------ abstract method `second` declared here
              |
              = help: implement `second()` in `ImplB`, or declare `ImplB` as `abstract`
              | +     @Override
              | +     public void second() {
              | +         throw new UnsupportedOperationException();
              | +     }

            error[J0230]: BadComp is not abstract and does not override abstract method compareTo(java.lang.String) in java.lang.Comparable
             --> TransitiveAbs.java:8:7
              |
            8 | class BadComp implements Comparable<String> {}
              |       ^^^^^^^
              |
              = help: implement `compareTo(java.lang.String)` in `BadComp`, or declare `BadComp` as `abstract`
              | +     @Override
              | +     public int compareTo(String arg0) {
              | +         throw new UnsupportedOperationException();
              | +     }

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn hierarchy_functional_interface_inherited_extra_and_marker() {
    assert_error_exact(
        "BadFIInherit.java",
        indoc! {"
            import java.io.Serializable;
            @FunctionalInterface
            interface TooMany extends Runnable {
                void extra();
            }
            @FunctionalInterface
            interface MarkerOnly extends Serializable {}
        "},
        indoc! {"
            BadFIInherit.java:3: error: Unexpected @FunctionalInterface annotation: TooMany is not a functional interface
            interface TooMany extends Runnable {
                      ^
            BadFIInherit.java:7: error: Unexpected @FunctionalInterface annotation: MarkerOnly is not a functional interface
            interface MarkerOnly extends Serializable {}
                      ^
            2 errors
        "},
        indoc! {"
            error[J0204]: Unexpected @FunctionalInterface annotation: TooMany is not a functional interface
             --> BadFIInherit.java:3:11
              |
            3 | interface TooMany extends Runnable {
              |           ^^^^^^^
              |
              = help: a `@FunctionalInterface` must be an interface with exactly one abstract method; adjust its abstract methods or remove `@FunctionalInterface`

            error[J0204]: Unexpected @FunctionalInterface annotation: MarkerOnly is not a functional interface
             --> BadFIInherit.java:7:11
              |
            7 | interface MarkerOnly extends Serializable {}
              |           ^^^^^^^^^^
              |
              = help: a `@FunctionalInterface` must be an interface with exactly one abstract method; adjust its abstract methods or remove `@FunctionalInterface`

            error: aborting due to 2 previous errors
        "},
    );
}
