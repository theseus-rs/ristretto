//! Name resolution, duplicate declaration, static access, and inheritance cycle error tests
//! (`J0100` `UNRESOLVED`, `J0101` `DUPLICATE`, `J0102` `ACCESS`, `J0103` `CYCLE`) with complete
//! exact multi-line verification of BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::{assert_error_exact, assert_multi_file_error_exact};
use indoc::indoc;

// ---------------------------------------------------------------------------
// J0100 — UNRESOLVED
// ---------------------------------------------------------------------------

#[test]
fn unresolved_class_in_field_and_local() {
    assert_error_exact(
        "UnresClass.java",
        indoc! {"
            public class UnresClass {
                NoSuchType field;
                void m() {
                    GhostType local = null;
                }
            }
        "},
        indoc! {"
            UnresClass.java:2: error: cannot find symbol
                NoSuchType field;
                ^
              symbol:   class NoSuchType
            UnresClass.java:4: error: cannot find symbol
                    GhostType local = null;
                    ^
              symbol:   class GhostType
            2 errors
        "},
        indoc! {"
            error[J0110]: cannot resolve type `NoSuchType`
             --> UnresClass.java:2:5
              |
            2 |     NoSuchType field;
              |     ^^^^^^^^^^
              |
              = note: symbol:   class NoSuchType
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostType`
             --> UnresClass.java:4:9
              |
            4 |         GhostType local = null;
              |         ^^^^^^^^^
              |
              = note: symbol:   class GhostType
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn unresolved_local_variable() {
    assert_error_exact(
        "UnresVar.java",
        indoc! {"
            public class UnresVar {
                int f() {
                    return missingVar + 1;
                }
            }
        "},
        indoc! {"
            UnresVar.java:3: error: cannot find symbol
                    return missingVar + 1;
                           ^
              symbol:   variable missingVar
            1 error
        "},
        indoc! {"
            error[J0111]: cannot resolve symbol `missingVar`
             --> UnresVar.java:3:16
              |
            3 |         return missingVar + 1;
              |                ^^^^^^^^^^
              |
              = note: symbol:   variable missingVar
              = help: declare `missingVar` as a local variable, parameter, or field before using it

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn unresolved_static_and_instance_field() {
    assert_error_exact(
        "UnresField.java",
        indoc! {"
            public class UnresField {
                void m(String s) {
                    int a = String.NO_SUCH_STATIC;
                    int b = s.noSuchInst;
                }
            }
        "},
        indoc! {"
            UnresField.java:3: error: cannot find symbol
                    int a = String.NO_SUCH_STATIC;
                                   ^
              symbol:   variable NO_SUCH_STATIC
              location: class java.lang.String
            UnresField.java:4: error: cannot find symbol
                    int b = s.noSuchInst;
                              ^
              symbol:   variable noSuchInst
              location: type java.lang.String
            2 errors
        "},
        indoc! {"
            error[J0100]: cannot find symbol
             --> UnresField.java:3:24
              |
            3 |         int a = String.NO_SUCH_STATIC;
              |                        ^^^^^^^^^^^^^^
              |
              = note: symbol:   variable NO_SUCH_STATIC
              = note: location: class java.lang.String
              = help: check the field name and visibility on `java.lang.String`

            error[J0111]: cannot resolve field `noSuchInst` in `java.lang.String`
             --> UnresField.java:4:19
              |
            4 |         int b = s.noSuchInst;
              |                   ^^^^^^^^^^
              |
              = note: symbol:   variable noSuchInst
              = note: location: type java.lang.String
              = help: check the field name and visibility on `java.lang.String`

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn unresolved_unqualified_static_and_instance_method() {
    assert_error_exact(
        "UnresMethod.java",
        indoc! {"
            public class UnresMethod {
                void m(String s) {
                    nope();
                    String.staticNope();
                    s.instNope();
                }
            }
        "},
        indoc! {"
            UnresMethod.java:3: error: cannot find symbol
                    nope();
                    ^
              symbol:   method nope()
            UnresMethod.java:4: error: cannot find symbol
                    String.staticNope();
                           ^
              symbol:   method staticNope()
              location: class java.lang.String
            UnresMethod.java:5: error: cannot find symbol
                    s.instNope();
                      ^
              symbol:   method instNope()
              location: class java.lang.String
            3 errors
        "},
        indoc! {"
            error[J0112]: cannot resolve method `nope()`
             --> UnresMethod.java:3:9
              |
            3 |         nope();
              |         ^^^^
              |
              = note: symbol:   method nope()
              = help: check the method name or import it statically if it is defined in another class

            error[J0100]: cannot find symbol
             --> UnresMethod.java:4:16
              |
            4 |         String.staticNope();
              |                ^^^^^^^^^^
              |
              = note: symbol:   method staticNope()
              = note: location: class java.lang.String
              = help: check the method name, receiver type, and visibility for `staticNope`

            error[J0100]: cannot find symbol
             --> UnresMethod.java:5:11
              |
            5 |         s.instNope();
              |           ^^^^^^^^
              |
              = note: symbol:   method instNope()
              = note: location: class java.lang.String
              = help: check the method name, receiver type, and visibility for `instNope`

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn unresolved_method_on_primitive_type() {
    assert_error_exact(
        "PrimCall.java",
        indoc! {"
            public class PrimCall {
                void m(int x) {
                    x.foo();
                }
            }
        "},
        indoc! {"
            PrimCall.java:3: error: int cannot be dereferenced
                    x.foo();
                    ^
            1 error
        "},
        indoc! {"
            error[J0200]: int cannot be dereferenced
             --> PrimCall.java:3:9
              |
            3 |         x.foo();
              |         ^
              |
              = help: primitive type `int` has no methods; use a static helper (e.g., `String.valueOf(...)`) or its wrapper class

            error: aborting due to 1 previous error
        "},
    );
}

// ---------------------------------------------------------------------------
// J0101 — DUPLICATE
// ---------------------------------------------------------------------------

#[test]
fn duplicate_class_in_same_file_and_across_files() {
    assert_error_exact(
        "DupCls.java",
        indoc! {"
            class Foo {}
            class Foo {}
        "},
        indoc! {"
            DupCls.java:2: error: duplicate class: Foo
            class Foo {}
                  ^
            1 error
        "},
        indoc! {"
            error[J0101]: duplicate class: Foo
             --> DupCls.java:2:7
              |
            2 | class Foo {}
              |       ^^^
             ::: DupCls.java:1:7
              |
            1 | class Foo {}
              |       --- previous definition of `Foo` here
              |
              = help: rename one of the types or place it in a different package

            error: aborting due to 1 previous error
        "},
    );

    assert_multi_file_error_exact(
        &[
            ("p/A.java", "package p;\nclass Shared {}\n"),
            ("p/B.java", "package p;\nclass Shared {}\n"),
        ],
        indoc! {"
            p/B.java:2: error: duplicate class: p.Shared
            class Shared {}
                  ^
            1 error
        "},
        indoc! {"
            error[J0101]: duplicate class: p.Shared
             --> p/B.java:2:7
              |
            2 | class Shared {}
              |       ^^^^^^
             ::: p/A.java:2:7
              |
            2 | class Shared {}
              |       ------ previous definition of `Shared` here
              |
              = help: rename one of the types or place it in a different package

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn duplicate_field_and_local_variable() {
    assert_error_exact(
        "DupField.java",
        indoc! {"
            public class DupField {
                int x;
                String x;
            }
        "},
        indoc! {"
            DupField.java:3: error: variable x is already defined in class DupField
                String x;
                       ^
            1 error
        "},
        indoc! {"
            error[J0101]: variable x is already defined in class DupField
             --> DupField.java:3:12
              |
            3 |     String x;
              |            ^
             ::: DupField.java:2:9
              |
            2 |     int x;
              |         - previous definition of `x` here
              |
              = help: rename one of the fields or remove the duplicate declaration

            error: aborting due to 1 previous error
        "},
    );

    assert_error_exact(
        "DupLocal.java",
        indoc! {"
            public class DupLocal {
                void m(int a) {
                    int a = 2;
                }
            }
        "},
        indoc! {"
            DupLocal.java:3: error: variable a is already defined in this scope
                    int a = 2;
                        ^
            1 error
        "},
        indoc! {"
            error[J0101]: variable a is already defined in this scope
             --> DupLocal.java:3:13
              |
            3 |         int a = 2;
              |             ^
             ::: DupLocal.java:2:16
              |
            2 |     void m(int a) {
              |                - previous definition of `a` here
              |
              = help: rename this variable or remove the duplicate declaration

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn duplicate_method_same_signature_and_same_erasure() {
    assert_error_exact(
        "DupMethod.java",
        indoc! {"
            import java.util.List;
            public class DupMethod {
                void f(List<String> a) {}
                void f(List<Integer> b) {}
            }
        "},
        indoc! {"
            DupMethod.java:4: error: method f is already defined in class DupMethod
                void f(List<Integer> b) {}
                     ^
            1 error
        "},
        indoc! {"
            error[J0101]: method f is already defined in class DupMethod
             --> DupMethod.java:4:10
              |
            4 |     void f(List<Integer> b) {}
              |          ^
             ::: DupMethod.java:3:10
              |
            3 |     void f(List<String> a) {}
              |          - previous definition of `f` here
              |
              = help: change the method name or parameter types, or remove the duplicate declaration

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn duplicate_repeated_interface() {
    assert_error_exact(
        "RepIface.java",
        indoc! {"
            public class RepIface implements Runnable, Runnable {
                public void run() {}
            }
        "},
        indoc! {"
            RepIface.java:1: error: repeated interface java.lang.Runnable
            public class RepIface implements Runnable, Runnable {
                         ^
            1 error
        "},
        indoc! {"
            error[J0101]: repeated interface java.lang.Runnable
             --> RepIface.java:1:14
              |
            1 | public class RepIface implements Runnable, Runnable {
              |              ^^^^^^^^
              |
              = help: remove the duplicate `java.lang.Runnable` from the interface list

            error: aborting due to 1 previous error
        "},
    );
}

// ---------------------------------------------------------------------------
// J0102 — ACCESS (static context violations)
// ---------------------------------------------------------------------------

#[test]
fn access_non_static_this_field_and_method_from_static_context() {
    assert_error_exact(
        "StaticCtx.java",
        indoc! {"
            public class StaticCtx {
                int count;
                void inst() {}
                static void bad() {
                    Object o = this;
                    int a = count;
                    int b = StaticCtx.count;
                    inst();
                    StaticCtx.inst();
                }
            }
        "},
        indoc! {"
            StaticCtx.java:5: error: non-static variable this cannot be referenced from a static context
                    Object o = this;
                               ^
            StaticCtx.java:6: error: non-static variable count cannot be referenced from a static context
                    int a = count;
                            ^
            StaticCtx.java:7: error: non-static variable count cannot be referenced from a static context
                    int b = StaticCtx.count;
                                      ^
            StaticCtx.java:8: error: non-static method inst cannot be referenced from a static context
                    inst();
                    ^
            StaticCtx.java:9: error: non-static method inst cannot be referenced from a static context
                    StaticCtx.inst();
                              ^
            5 errors
        "},
        indoc! {"
            error[J0102]: non-static variable this cannot be referenced from a static context
             --> StaticCtx.java:5:20
              |
            5 |         Object o = this;
              |                    ^^^^
              |
              = help: remove `static` from the enclosing method, or create an instance to access instance members

            error[J0102]: non-static variable count cannot be referenced from a static context
             --> StaticCtx.java:6:17
              |
            6 |         int a = count;
              |                 ^^^^^
              |
              = help: declare `count` as `static`, or access it through an instance

            error[J0102]: non-static variable count cannot be referenced from a static context
             --> StaticCtx.java:7:27
              |
            7 |         int b = StaticCtx.count;
              |                           ^^^^^
              |
              = help: declare `count` as `static`, or access it on an instance of `StaticCtx`

            error[J0102]: non-static method inst cannot be referenced from a static context
             --> StaticCtx.java:8:9
              |
            8 |         inst();
              |         ^^^^
              |
              = help: declare `inst` as `static`, or invoke it on an instance

            error[J0102]: non-static method inst cannot be referenced from a static context
             --> StaticCtx.java:9:19
              |
            9 |         StaticCtx.inst();
              |                   ^^^^
              |
              = help: declare `inst` as `static`, or call it on an instance of `StaticCtx`

            error: aborting due to 5 previous errors
        "},
    );
}

// ---------------------------------------------------------------------------
// J0103 — CYCLE
// ---------------------------------------------------------------------------

#[test]
fn unresolved_method_on_intersection_type_variable() {
    assert_error_exact(
        "InterUnres.java",
        indoc! {"
            public class InterUnres {
                <T extends Runnable & Comparable<T>> void f(T t) {
                    t.missingOnBoth();
                }
            }
        "},
        indoc! {"
            InterUnres.java:3: error: cannot find symbol
                    t.missingOnBoth();
                      ^
              symbol:   method missingOnBoth()
              location: type T
            1 error
        "},
        indoc! {"
            error[J0100]: cannot find symbol
             --> InterUnres.java:3:11
              |
            3 |         t.missingOnBoth();
              |           ^^^^^^^^^^^^^
              |
              = note: symbol:   method missingOnBoth()
              = note: location: type T
              = help: check the method name, receiver type, and visibility for `missingOnBoth`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn cycle_cross_file_inheritance() {
    assert_multi_file_error_exact(
        &[
            ("A.java", "class A extends B {}\n"),
            ("B.java", "class B extends A {}\n"),
        ],
        indoc! {"
            A.java:1: error: cyclic inheritance involving A
            class A extends B {}
                  ^
            B.java:1: error: cyclic inheritance involving B
            class B extends A {}
                  ^
            2 errors
        "},
        indoc! {"
            error[J0103]: cyclic inheritance involving A
             --> A.java:1:7
              |
            1 | class A extends B {}
              |       ^
             ::: B.java:1:7
              |
            1 | class B extends A {}
              |       - `B` participates in the cycle here
              |
              = note: inheritance cycle: A -> B -> A
              = help: break the inheritance cycle so `A` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving B
             --> B.java:1:7
              |
            1 | class B extends A {}
              |       ^
             ::: A.java:1:7
              |
            1 | class A extends B {}
              |       - `A` participates in the cycle here
              |
              = note: inheritance cycle: B -> A -> B
              = help: break the inheritance cycle so `B` does not directly or indirectly extend itself

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn cycle_direct_self_inheritance() {
    assert_error_exact(
        "SelfCycle.java",
        "class SelfCycle extends SelfCycle {}\n",
        indoc! {"
            SelfCycle.java:1: error: cyclic inheritance involving SelfCycle
            class SelfCycle extends SelfCycle {}
                  ^
            1 error
        "},
        indoc! {"
            error[J0103]: cyclic inheritance involving SelfCycle
             --> SelfCycle.java:1:7
              |
            1 | class SelfCycle extends SelfCycle {}
              |       ^^^^^^^^^
              |
              = note: inheritance cycle: SelfCycle -> SelfCycle
              = help: break the inheritance cycle so `SelfCycle` does not directly or indirectly extend itself

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn cycle_mutual_class_and_interface_inheritance() {
    assert_error_exact(
        "MutualCycle.java",
        indoc! {"
            class A extends B {}
            class B extends A {}
        "},
        indoc! {"
            MutualCycle.java:1: error: cyclic inheritance involving A
            class A extends B {}
                  ^
            MutualCycle.java:2: error: cyclic inheritance involving B
            class B extends A {}
                  ^
            2 errors
        "},
        indoc! {"
            error[J0103]: cyclic inheritance involving A
             --> MutualCycle.java:1:7
              |
            1 | class A extends B {}
              |       ^
             ::: MutualCycle.java:2:7
              |
            2 | class B extends A {}
              |       - `B` participates in the cycle here
              |
              = note: inheritance cycle: A -> B -> A
              = help: break the inheritance cycle so `A` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving B
             --> MutualCycle.java:2:7
              |
            2 | class B extends A {}
              |       ^
             ::: MutualCycle.java:1:7
              |
            1 | class A extends B {}
              |       - `A` participates in the cycle here
              |
              = note: inheritance cycle: B -> A -> B
              = help: break the inheritance cycle so `B` does not directly or indirectly extend itself

            error: aborting due to 2 previous errors
        "},
    );

    assert_error_exact(
        "IfaceCycle.java",
        indoc! {"
            interface I extends J {}
            interface J extends K {}
            interface K extends I {}
        "},
        indoc! {"
            IfaceCycle.java:1: error: cyclic inheritance involving I
            interface I extends J {}
                      ^
            IfaceCycle.java:2: error: cyclic inheritance involving J
            interface J extends K {}
                      ^
            IfaceCycle.java:3: error: cyclic inheritance involving K
            interface K extends I {}
                      ^
            3 errors
        "},
        indoc! {"
            error[J0103]: cyclic inheritance involving I
             --> IfaceCycle.java:1:11
              |
            1 | interface I extends J {}
              |           ^
             ::: IfaceCycle.java:2:11
              |
            2 | interface J extends K {}
              |           - `J` participates in the cycle here
             ::: IfaceCycle.java:3:11
              |
            3 | interface K extends I {}
              |           - `K` participates in the cycle here
              |
              = note: inheritance cycle: I -> J -> K -> I
              = help: break the inheritance cycle so `I` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving J
             --> IfaceCycle.java:2:11
              |
            2 | interface J extends K {}
              |           ^
             ::: IfaceCycle.java:3:11
              |
            3 | interface K extends I {}
              |           - `K` participates in the cycle here
             ::: IfaceCycle.java:1:11
              |
            1 | interface I extends J {}
              |           - `I` participates in the cycle here
              |
              = note: inheritance cycle: J -> K -> I -> J
              = help: break the inheritance cycle so `J` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving K
             --> IfaceCycle.java:3:11
              |
            3 | interface K extends I {}
              |           ^
             ::: IfaceCycle.java:1:11
              |
            1 | interface I extends J {}
              |           - `I` participates in the cycle here
             ::: IfaceCycle.java:2:11
              |
            2 | interface J extends K {}
              |           - `J` participates in the cycle here
              |
              = note: inheritance cycle: K -> I -> J -> K
              = help: break the inheritance cycle so `K` does not directly or indirectly extend itself

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn unresolved_types_in_cast_instanceof_new_array_and_catch() {
    assert_error_exact(
        "MissingExprTypes.java",
        indoc! {"
            public class MissingExprTypes {
                void m(Object o) {
                    Object a = (GhostCast) o;
                    boolean b = o instanceof GhostInst;
                    Object c = new GhostNew();
                    Object d = new GhostArr[2];
                    Class<?> e = GhostLit.class;
                    try {
                    } catch (GhostEx ex) {
                    }
                }
            }
        "},
        indoc! {"
            MissingExprTypes.java:3: error: cannot find symbol
                    Object a = (GhostCast) o;
                                ^
              symbol:   class GhostCast
            MissingExprTypes.java:4: error: cannot find symbol
                    boolean b = o instanceof GhostInst;
                                             ^
              symbol:   class GhostInst
            MissingExprTypes.java:5: error: cannot find symbol
                    Object c = new GhostNew();
                                   ^
              symbol:   class GhostNew
            MissingExprTypes.java:6: error: cannot find symbol
                    Object d = new GhostArr[2];
                                   ^
              symbol:   class GhostArr
            MissingExprTypes.java:7: error: cannot find symbol
                    Class<?> e = GhostLit.class;
                                 ^
              symbol:   class GhostLit
            MissingExprTypes.java:9: error: cannot find symbol
                    } catch (GhostEx ex) {
                             ^
              symbol:   class GhostEx
            6 errors
        "},
        indoc! {"
            error[J0110]: cannot resolve type `GhostCast`
             --> MissingExprTypes.java:3:21
              |
            3 |         Object a = (GhostCast) o;
              |                     ^^^^^^^^^
              |
              = note: symbol:   class GhostCast
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostInst`
             --> MissingExprTypes.java:4:34
              |
            4 |         boolean b = o instanceof GhostInst;
              |                                  ^^^^^^^^^
              |
              = note: symbol:   class GhostInst
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostNew`
             --> MissingExprTypes.java:5:24
              |
            5 |         Object c = new GhostNew();
              |                        ^^^^^^^^
              |
              = note: symbol:   class GhostNew
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostArr`
             --> MissingExprTypes.java:6:24
              |
            6 |         Object d = new GhostArr[2];
              |                        ^^^^^^^^
              |
              = note: symbol:   class GhostArr
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostLit`
             --> MissingExprTypes.java:7:22
              |
            7 |         Class<?> e = GhostLit.class;
              |                      ^^^^^^^^
              |
              = note: symbol:   class GhostLit
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostEx`
             --> MissingExprTypes.java:9:18
              |
            9 |         } catch (GhostEx ex) {
              |                  ^^^^^^^
              |
              = note: symbol:   class GhostEx
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error: aborting due to 6 previous errors
        "},
    );
}

#[test]
fn unresolved_types_in_header_extends_implements_bound_and_throws() {
    assert_error_exact(
        "MissingHeader.java",
        indoc! {"
            public class MissingHeader<T extends GhostBound>
                    extends GhostBase
                    implements GhostIface {
                GhostRet m(GhostParam p) throws GhostThrows {
                    return null;
                }
            }
        "},
        indoc! {"
            MissingHeader.java:1: error: cannot find symbol
            public class MissingHeader<T extends GhostBound>
                                                 ^
              symbol:   class GhostBound
            MissingHeader.java:2: error: cannot find symbol
                    extends GhostBase
                            ^
              symbol:   class GhostBase
            MissingHeader.java:3: error: cannot find symbol
                    implements GhostIface {
                               ^
              symbol:   class GhostIface
            MissingHeader.java:4: error: cannot find symbol
                GhostRet m(GhostParam p) throws GhostThrows {
                ^
              symbol:   class GhostRet
            MissingHeader.java:4: error: cannot find symbol
                GhostRet m(GhostParam p) throws GhostThrows {
                           ^
              symbol:   class GhostParam
            MissingHeader.java:4: error: cannot find symbol
                GhostRet m(GhostParam p) throws GhostThrows {
                                                ^
              symbol:   class GhostThrows
            6 errors
        "},
        indoc! {"
            error[J0110]: cannot resolve type `GhostBound`
             --> MissingHeader.java:1:38
              |
            1 | public class MissingHeader<T extends GhostBound>
              |                                      ^^^^^^^^^^
              |
              = note: symbol:   class GhostBound
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostBase`
             --> MissingHeader.java:2:17
              |
            2 |         extends GhostBase
              |                 ^^^^^^^^^
              |
              = note: symbol:   class GhostBase
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostIface`
             --> MissingHeader.java:3:20
              |
            3 |         implements GhostIface {
              |                    ^^^^^^^^^^
              |
              = note: symbol:   class GhostIface
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostRet`
             --> MissingHeader.java:4:5
              |
            4 |     GhostRet m(GhostParam p) throws GhostThrows {
              |     ^^^^^^^^
              |
              = note: symbol:   class GhostRet
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostParam`
             --> MissingHeader.java:4:16
              |
            4 |     GhostRet m(GhostParam p) throws GhostThrows {
              |                ^^^^^^^^^^
              |
              = note: symbol:   class GhostParam
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0110]: cannot resolve type `GhostThrows`
             --> MissingHeader.java:4:37
              |
            4 |     GhostRet m(GhostParam p) throws GhostThrows {
              |                                     ^^^^^^^^^^^
              |
              = note: symbol:   class GhostThrows
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error: aborting due to 6 previous errors
        "},
    );
}

#[test]
fn duplicate_nested_class_param_shadowing_and_constructor() {
    assert_error_exact(
        "DupMore.java",
        indoc! {"
            public class DupMore {
                static class Inner {}
                static class Inner {}
                DupMore(int a) {}
                DupMore(int b) {}
                void m(int p) {
                    int p = 1;
                }
            }
        "},
        indoc! {"
            DupMore.java:3: error: duplicate class: DupMore$Inner
                static class Inner {}
                             ^
            DupMore.java:5: error: method <init> is already defined in class DupMore
                DupMore(int b) {}
                ^
            DupMore.java:7: error: variable p is already defined in this scope
                    int p = 1;
                        ^
            3 errors
        "},
        indoc! {"
            error[J0101]: duplicate class: DupMore$Inner
             --> DupMore.java:3:18
              |
            3 |     static class Inner {}
              |                  ^^^^^
             ::: DupMore.java:2:18
              |
            2 |     static class Inner {}
              |                  ----- previous definition of `Inner` here
              |
              = help: rename one of the types or place it in a different package

            error[J0101]: method <init> is already defined in class DupMore
             --> DupMore.java:5:5
              |
            5 |     DupMore(int b) {}
              |     ^^^^^^^
             ::: DupMore.java:4:5
              |
            4 |     DupMore(int a) {}
              |     ------- previous definition of `<init>` here
              |
              = help: change the method name or parameter types, or remove the duplicate declaration

            error[J0101]: variable p is already defined in this scope
             --> DupMore.java:7:13
              |
            7 |         int p = 1;
              |             ^
             ::: DupMore.java:6:16
              |
            6 |     void m(int p) {
              |                - previous definition of `p` here
              |
              = help: rename this variable or remove the duplicate declaration

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn access_qualified_static_context_and_static_initializer() {
    assert_error_exact(
        "StaticInitCtx.java",
        indoc! {"
            public class StaticInitCtx {
                int field = 1;
                void inst() {}
                static {
                    Object o = this;
                    int a = field;
                    inst();
                }
                void other() {
                    int b = StaticInitCtx.field;
                    StaticInitCtx.inst();
                }
            }
        "},
        indoc! {"
            StaticInitCtx.java:5: error: non-static variable this cannot be referenced from a static context
                    Object o = this;
                               ^
            StaticInitCtx.java:6: error: non-static variable field cannot be referenced from a static context
                    int a = field;
                            ^
            StaticInitCtx.java:7: error: non-static method inst cannot be referenced from a static context
                    inst();
                    ^
            StaticInitCtx.java:10: error: non-static variable field cannot be referenced from a static context
                    int b = StaticInitCtx.field;
                                          ^
            StaticInitCtx.java:11: error: non-static method inst cannot be referenced from a static context
                    StaticInitCtx.inst();
                                  ^
            5 errors
        "},
        indoc! {"
            error[J0102]: non-static variable this cannot be referenced from a static context
             --> StaticInitCtx.java:5:20
              |
            5 |         Object o = this;
              |                    ^^^^
              |
              = help: remove `static` from the enclosing method, or create an instance to access instance members

            error[J0102]: non-static variable field cannot be referenced from a static context
             --> StaticInitCtx.java:6:17
              |
            6 |         int a = field;
              |                 ^^^^^
              |
              = help: declare `field` as `static`, or access it through an instance

            error[J0102]: non-static method inst cannot be referenced from a static context
             --> StaticInitCtx.java:7:9
              |
            7 |         inst();
              |         ^^^^
              |
              = help: declare `inst` as `static`, or invoke it on an instance

            error[J0102]: non-static variable field cannot be referenced from a static context
              --> StaticInitCtx.java:10:31
               |
            10 |         int b = StaticInitCtx.field;
               |                               ^^^^^
               |
               = help: declare `field` as `static`, or access it on an instance of `StaticInitCtx`

            error[J0102]: non-static method inst cannot be referenced from a static context
              --> StaticInitCtx.java:11:23
               |
            11 |         StaticInitCtx.inst();
               |                       ^^^^
               |
               = help: declare `inst` as `static`, or call it on an instance of `StaticInitCtx`

            error: aborting due to 5 previous errors
        "},
    );
}

#[test]
fn duplicate_repeated_interface_on_interface_extends() {
    assert_error_exact(
        "RepIfaceExt.java",
        indoc! {"
            interface Base {}
            interface Sub extends Base, Base {}
        "},
        indoc! {"
            RepIfaceExt.java:2: error: repeated interface Base
            interface Sub extends Base, Base {}
                      ^
            1 error
        "},
        indoc! {"
            error[J0101]: repeated interface Base
             --> RepIfaceExt.java:2:11
              |
            2 | interface Sub extends Base, Base {}
              |           ^^^
              |
              = help: remove the duplicate `Base` from the interface list

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn cycle_three_way_class_and_self_interface_inheritance() {
    assert_error_exact(
        "CycleThree.java",
        indoc! {"
            class A extends B {}
            class B extends C {}
            class C extends A {}
            interface SelfI extends SelfI {}
        "},
        indoc! {"
            CycleThree.java:1: error: cyclic inheritance involving A
            class A extends B {}
                  ^
            CycleThree.java:2: error: cyclic inheritance involving B
            class B extends C {}
                  ^
            CycleThree.java:3: error: cyclic inheritance involving C
            class C extends A {}
                  ^
            CycleThree.java:4: error: cyclic inheritance involving SelfI
            interface SelfI extends SelfI {}
                      ^
            4 errors
        "},
        indoc! {"
            error[J0103]: cyclic inheritance involving A
             --> CycleThree.java:1:7
              |
            1 | class A extends B {}
              |       ^
             ::: CycleThree.java:2:7
              |
            2 | class B extends C {}
              |       - `B` participates in the cycle here
             ::: CycleThree.java:3:7
              |
            3 | class C extends A {}
              |       - `C` participates in the cycle here
              |
              = note: inheritance cycle: A -> B -> C -> A
              = help: break the inheritance cycle so `A` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving B
             --> CycleThree.java:2:7
              |
            2 | class B extends C {}
              |       ^
             ::: CycleThree.java:3:7
              |
            3 | class C extends A {}
              |       - `C` participates in the cycle here
             ::: CycleThree.java:1:7
              |
            1 | class A extends B {}
              |       - `A` participates in the cycle here
              |
              = note: inheritance cycle: B -> C -> A -> B
              = help: break the inheritance cycle so `B` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving C
             --> CycleThree.java:3:7
              |
            3 | class C extends A {}
              |       ^
             ::: CycleThree.java:1:7
              |
            1 | class A extends B {}
              |       - `A` participates in the cycle here
             ::: CycleThree.java:2:7
              |
            2 | class B extends C {}
              |       - `B` participates in the cycle here
              |
              = note: inheritance cycle: C -> A -> B -> C
              = help: break the inheritance cycle so `C` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving SelfI
             --> CycleThree.java:4:11
              |
            4 | interface SelfI extends SelfI {}
              |           ^^^^^
              |
              = note: inheritance cycle: SelfI -> SelfI
              = help: break the inheritance cycle so `SelfI` does not directly or indirectly extend itself

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn guidance_fuzzy_did_you_mean_variable_field_method_and_type() {
    assert_error_exact(
        "Typos.java",
        indoc! {"
            public class Typos {
                int value;
                Strng label;
                void run(String text) {
                    int counter = 1;
                    int a = couter;
                    int b = this.vlaue;
                    int c = text.lenght();
                }
            }
        "},
        indoc! {"
            Typos.java:3: error: cannot find symbol
                Strng label;
                ^
              symbol:   class Strng
            Typos.java:6: error: cannot find symbol
                    int a = couter;
                            ^
              symbol:   variable couter
            Typos.java:7: error: cannot find symbol
                    int b = this.vlaue;
                                 ^
              symbol:   variable vlaue
              location: type Typos
            Typos.java:8: error: cannot find symbol
                    int c = text.lenght();
                                 ^
              symbol:   method lenght()
              location: class java.lang.String
            4 errors
        "},
        indoc! {"
            error[J0110]: cannot resolve type `Strng`
             --> Typos.java:3:5
              |
            3 |     Strng label;
              |     ^^^^^
              |
              = note: symbol:   class Strng
              = help: did you mean `String`?
            3 |     String label;
              |     ~~~~~~

            error[J0111]: cannot resolve symbol `couter`
             --> Typos.java:6:17
              |
            6 |         int a = couter;
              |                 ^^^^^^
              |
              = note: symbol:   variable couter
              = help: did you mean `counter`?
            6 |         int a = counter;
              |                 ~~~~~~~

            error[J0111]: cannot resolve field `vlaue` in `Typos`
             --> Typos.java:7:22
              |
            7 |         int b = this.vlaue;
              |                      ^^^^^
              |
              = note: symbol:   variable vlaue
              = note: location: type Typos
              = help: did you mean `value`?
            7 |         int b = this.value;
              |                      ~~~~~

            error[J0100]: cannot find symbol
             --> Typos.java:8:22
              |
            8 |         int c = text.lenght();
              |                      ^^^^^^
              |
              = note: symbol:   method lenght()
              = note: location: class java.lang.String
              = help: did you mean `length(...)`?
            8 |         int c = text.length();
              |                      ~~~~~~

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn guidance_missing_common_jdk_import_field_method_confusion_and_private_label() {
    assert_error_exact(
        "Hints.java",
        indoc! {"
            class Secret {
                private int hidden = 7;
            }
            public class Hints {
                int count;
                List<String> items;
                void run(String s, Secret sec) {
                    int n = s.length;
                    int c = this.count();
                    int h = sec.hidden;
                    Object a = Arrays.asList(s);
                }
            }
        "},
        indoc! {"
            Hints.java:6: error: cannot find symbol
                List<String> items;
                ^
              symbol:   class List
            Hints.java:8: error: cannot find symbol
                    int n = s.length;
                              ^
              symbol:   variable length
              location: type java.lang.String
            Hints.java:9: error: cannot find symbol
                    int c = this.count();
                                 ^
              symbol:   method count()
              location: class Hints
            Hints.java:10: error: hidden has private access in Secret
                    int h = sec.hidden;
                                ^
            Hints.java:11: error: cannot find symbol
                    Object a = Arrays.asList(s);
                               ^
              symbol:   variable Arrays
            5 errors
        "},
        indoc! {"
            error[J0110]: cannot resolve type `List`
             --> Hints.java:6:5
              |
            6 |     List<String> items;
              |     ^^^^^^^^^^^^
              |
              = note: symbol:   class List
              = help: consider importing `java.util.List`: `import java.util.List;`
              = help: Import 'java.util.List'
              | + import java.util.List;
              = help: Import 'java.awt.List'
              | + import java.awt.List;

            error[J0111]: cannot resolve field `length` in `java.lang.String`
             --> Hints.java:8:19
              |
            8 |         int n = s.length;
              |                   ^^^^^^
              |
              = note: symbol:   variable length
              = note: location: type java.lang.String
              = help: there is a method named `length(...)` on `java.lang.String`; did you forget `()`?
            8 |         int n = s.length();
              |                         ++

            error[J0100]: cannot find symbol
             --> Hints.java:9:22
              |
            9 |         int c = this.count();
              |                      ^^^^^
              |
              = note: symbol:   method count()
              = note: location: class Hints
              = help: there is a field named `count` on this type; remove `()` to access it

            error[J0102]: hidden has private access in Secret
              --> Hints.java:10:21
               |
            10 |         int h = sec.hidden;
               |                     ^^^^^^
              ::: Hints.java:2:17
               |
             2 |     private int hidden = 7;
               |                 ------ `hidden` declared here
               |
               = help: widen `hidden`'s visibility in `Secret` or expose a getter/setter method

            error[J0111]: cannot resolve symbol `Arrays`
              --> Hints.java:11:20
               |
            11 |         Object a = Arrays.asList(s);
               |                    ^^^^^^
               |
               = note: symbol:   variable Arrays
               = help: consider importing `java.util.Arrays`: `import java.util.Arrays;`
               | + import java.util.Arrays;

            error: aborting due to 5 previous errors
        "},
    );
}
