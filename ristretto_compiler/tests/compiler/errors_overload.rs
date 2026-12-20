//! Overload resolution and method reference error tests (`J0201` / `DiagnosticCode::OVERLOAD`)
//! with complete exact multi-line verification of BOTH `ErrorFormat::Classic` and
//! `ErrorFormat::Annotated`.

use crate::harness::assert_error_exact;
use indoc::indoc;

#[test]
fn overload_wrong_argument_count_and_types() {
    assert_error_exact(
        "BadCall.java",
        indoc! {r#"
            public class BadCall {
                static void f(int a) {}
                static void f(String a, int b) {}
                void m() {
                    f();
                    f("onlyOne");
                    f(1, 2, 3);
                }
            }
        "#},
        indoc! {r#"
            BadCall.java:5: error: no suitable method found for f()
                    f();
                    ^
            BadCall.java:6: error: no suitable method found for f(java.lang.String)
                    f("onlyOne");
                    ^
            BadCall.java:7: error: no suitable method found for f(int, int, int)
                    f(1, 2, 3);
                    ^
            3 errors
        "#},
        indoc! {r#"
            error[J0220]: cannot apply `f()` to any overload
             --> BadCall.java:5:9
              |
            5 |         f();
              |         ^
              |
              = note: candidate `f(int)` is not applicable: actual and formal argument lists differ in length (expected 1, found 0)
              = note: candidate `f(java.lang.String, int)` is not applicable: actual and formal argument lists differ in length (expected 2, found 0)
              = help: available overloads: `f(int)`, `f(java.lang.String, int)`

            error[J0220]: cannot apply `f(java.lang.String)` to any overload
             --> BadCall.java:6:9
              |
            6 |         f("onlyOne");
              |         ^
              |
              = note: candidate `f(int)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `int`)
              = note: candidate `f(java.lang.String, int)` is not applicable: actual and formal argument lists differ in length (expected 2, found 1)
              = help: available overloads: `f(int)`, `f(java.lang.String, int)`

            error[J0220]: cannot apply `f(int, int, int)` to any overload
             --> BadCall.java:7:9
              |
            7 |         f(1, 2, 3);
              |         ^
              |
              = note: candidate `f(int)` is not applicable: actual and formal argument lists differ in length (expected 1, found 3)
              = note: candidate `f(java.lang.String, int)` is not applicable: actual and formal argument lists differ in length (expected 2, found 3)
              = help: available overloads: `f(int)`, `f(java.lang.String, int)`

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn overload_no_suitable_constructor() {
    assert_error_exact(
        "BadCtor.java",
        indoc! {r#"
            public class BadCtor {
                BadCtor(int x) {}
                void m() {
                    new BadCtor("wrong");
                }
            }
        "#},
        indoc! {r#"
            BadCtor.java:4: error: no suitable constructor found for BadCtor(java.lang.String)
                    new BadCtor("wrong");
                    ^
            1 error
        "#},
        indoc! {r#"
            error[J0220]: cannot apply `BadCtor(java.lang.String)` to any overload
             --> BadCtor.java:4:9
              |
            4 |         new BadCtor("wrong");
              |         ^^^^^^^^^^^^^^^^^^^^
             ::: BadCtor.java:4:21
              |
            4 |         new BadCtor("wrong");
              |                     ------- expected `int`, found `java.lang.String`
             ::: BadCtor.java:2:5
              |
            2 |     BadCtor(int x) {}
              |     ------- `BadCtor(int)` declared here
              |
              = note: candidate `BadCtor(int)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `int`)
              = help: expected signature: `BadCtor(int)`

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn overload_invalid_method_reference() {
    assert_error_exact(
        "BadMRef.java",
        indoc! {"
            import java.util.function.Function;
            public class BadMRef {
                Function<String, Integer> f = String::noSuchMethod;
            }
        "},
        indoc! {"
            BadMRef.java:3: error: invalid method reference: cannot find matching method noSuchMethod in java.lang.String
                Function<String, Integer> f = String::noSuchMethod;
                                                      ^
            1 error
        "},
        indoc! {"
            error[J0201]: invalid method reference: cannot find matching method noSuchMethod in java.lang.String
             --> BadMRef.java:3:43
              |
            3 |     Function<String, Integer> f = String::noSuchMethod;
              |                                           ^^^^^^^^^^^^
              |
              = help: check the method name, receiver type, and visibility for `noSuchMethod`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn overload_static_instance_and_bound_method_ref_errors() {
    assert_error_exact(
        "OverloadMore.java",
        indoc! {r#"
            import java.util.function.Supplier;
            public class OverloadMore {
                void m(String s) {
                    int a = Math.max("a", "b");
                    String b = s.substring(1, 2, 3);
                    Supplier<Integer> c = s::noSuchInst;
                }
            }
        "#},
        indoc! {r#"
            OverloadMore.java:4: error: no suitable method found for max(java.lang.String, java.lang.String)
                    int a = Math.max("a", "b");
                                 ^
            OverloadMore.java:5: error: no suitable method found for substring(int, int, int)
                    String b = s.substring(1, 2, 3);
                                 ^
            OverloadMore.java:6: error: invalid method reference: cannot find matching method noSuchInst in java.lang.String
                    Supplier<Integer> c = s::noSuchInst;
                                             ^
            3 errors
        "#},
        indoc! {r#"
            error[J0220]: cannot apply `max(java.lang.String, java.lang.String)` to any overload
             --> OverloadMore.java:4:22
              |
            4 |         int a = Math.max("a", "b");
              |                      ^^^
              |
              = note: candidate `max(int, int)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `int`)
              = note: candidate `max(long, long)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `long`)
              = note: candidate `max(float, float)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `float`)
              = note: candidate `max(double, double)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `double`)
              = help: available overloads: `max(int, int)`, `max(long, long)`, `max(float, float)`, ...

            error[J0220]: cannot apply `substring(int, int, int)` to any overload
             --> OverloadMore.java:5:22
              |
            5 |         String b = s.substring(1, 2, 3);
              |                      ^^^^^^^^^
              |
              = note: candidate `substring(int)` is not applicable: actual and formal argument lists differ in length (expected 1, found 3)
              = note: candidate `substring(int, int)` is not applicable: actual and formal argument lists differ in length (expected 2, found 3)
              = help: available overloads: `substring(int)`, `substring(int, int)`

            error[J0201]: invalid method reference: cannot find matching method noSuchInst in java.lang.String
             --> OverloadMore.java:6:34
              |
            6 |         Supplier<Integer> c = s::noSuchInst;
              |                                  ^^^^^^^^^^
              |
              = help: check the method name, receiver type, and visibility for `noSuchInst`

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn overload_invalid_constructor_method_reference() {
    assert_error_exact(
        "BadCtorRef.java",
        indoc! {"
            import java.util.function.BiFunction;
            public class BadCtorRef {
                static class Box {
                    Box(int x) {}
                }
                BiFunction<Integer, Integer, Box> f = Box::new;
            }
        "},
        indoc! {"
            BadCtorRef.java:6: error: invalid method reference: cannot find matching method new in BadCtorRef$Box
                BiFunction<Integer, Integer, Box> f = Box::new;
                                                           ^
            1 error
        "},
        indoc! {"
            error[J0201]: invalid method reference: cannot find matching method new in BadCtorRef$Box
             --> BadCtorRef.java:6:48
              |
            6 |     BiFunction<Integer, Integer, Box> f = Box::new;
              |                                                ^^^
              |
              = help: check that `BadCtorRef.Box` declares a constructor matching the functional interface parameter types

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn overload_explicit_super_and_this_constructor_mismatch() {
    assert_error_exact(
        "BadSuperThisCtor.java",
        indoc! {r#"
            class Base {
                Base(int x) {}
            }
            public class BadSuperThisCtor extends Base {
                BadSuperThisCtor() {
                    super("wrong");
                }
                BadSuperThisCtor(String s) {
                    this(1, 2);
                }
            }
        "#},
        indoc! {r#"
            BadSuperThisCtor.java:6: error: no suitable constructor found for Base(java.lang.String)
                    super("wrong");
                    ^
            BadSuperThisCtor.java:9: error: no suitable constructor found for BadSuperThisCtor(int, int)
                    this(1, 2);
                    ^
            2 errors
        "#},
        indoc! {r#"
            error[J0220]: cannot apply `Base(java.lang.String)` to any overload
             --> BadSuperThisCtor.java:6:9
              |
            6 |         super("wrong");
              |         ^^^^^^^^^^^^^^^
             ::: BadSuperThisCtor.java:6:15
              |
            6 |         super("wrong");
              |               ------- expected `int`, found `java.lang.String`
             ::: BadSuperThisCtor.java:2:5
              |
            2 |     Base(int x) {}
              |     ---- `Base(int)` declared here
              |
              = note: candidate `Base(int)` is not applicable: argument #1 mismatch (`java.lang.String` cannot be converted to `int`)
              = help: expected signature: `Base(int)`

            error[J0220]: cannot apply `BadSuperThisCtor(int, int)` to any overload
             --> BadSuperThisCtor.java:9:9
              |
            9 |         this(1, 2);
              |         ^^^^^^^^^^^
              |
              = note: candidate `BadSuperThisCtor()` is not applicable: actual and formal argument lists differ in length (expected 0, found 2)
              = note: candidate `BadSuperThisCtor(java.lang.String)` is not applicable: actual and formal argument lists differ in length (expected 1, found 2)
              = help: available overloads: `BadSuperThisCtor()`, `BadSuperThisCtor(java.lang.String)`

            error: aborting due to 2 previous errors
        "#},
    );
}

#[test]
fn overload_missing_no_arg_constructor_when_explicit_ctor_declared() {
    assert_error_exact(
        "NoDefaultCtor.java",
        indoc! {"
            public class NoDefaultCtor {
                NoDefaultCtor(int x) {}
                void m() {
                    new NoDefaultCtor();
                }
            }
        "},
        indoc! {"
            NoDefaultCtor.java:4: error: no suitable constructor found for NoDefaultCtor()
                    new NoDefaultCtor();
                    ^
            1 error
        "},
        indoc! {"
            error[J0220]: cannot apply `NoDefaultCtor()` to any overload
             --> NoDefaultCtor.java:4:9
              |
            4 |         new NoDefaultCtor();
              |         ^^^^^^^^^^^^^^^^^^^
             ::: NoDefaultCtor.java:2:5
              |
            2 |     NoDefaultCtor(int x) {}
              |     ------------- `NoDefaultCtor(int)` declared here
              |
              = note: candidate `NoDefaultCtor(int)` is not applicable: actual and formal argument lists differ in length (expected 1, found 0)
              = help: expected signature: `NoDefaultCtor(int)`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn overload_varargs_incompatible_element_type() {
    assert_error_exact(
        "BadVarargs.java",
        indoc! {r#"
            public class BadVarargs {
                static void sum(int... nums) {}
                void m() {
                    sum(1, "bad");
                }
            }
        "#},
        indoc! {r#"
            BadVarargs.java:4: error: no suitable method found for sum(int, java.lang.String)
                    sum(1, "bad");
                    ^
            1 error
        "#},
        indoc! {r#"
            error[J0220]: cannot apply `sum(int, java.lang.String)` to any overload
             --> BadVarargs.java:4:9
              |
            4 |         sum(1, "bad");
              |         ^^^
             ::: BadVarargs.java:4:16
              |
            4 |         sum(1, "bad");
              |                ----- expected `int`, found `java.lang.String`
             ::: BadVarargs.java:2:17
              |
            2 |     static void sum(int... nums) {}
              |                 --- `sum(int...)` declared here
              |
              = note: candidate `sum(int...)` is not applicable: argument #2 mismatch (`java.lang.String` cannot be converted to `int`)
              = help: expected signature: `sum(int...)`

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn overload_unbound_instance_method_ref_wrong_sam_arity() {
    assert_error_exact(
        "BadUnboundMRef.java",
        indoc! {"
            import java.util.function.Function;
            public class BadUnboundMRef {
                Function<String, String> f = String::concat;
            }
        "},
        indoc! {"
            BadUnboundMRef.java:3: error: invalid method reference: cannot find matching method concat in java.lang.String
                Function<String, String> f = String::concat;
                                                     ^
            1 error
        "},
        indoc! {"
            error[J0201]: invalid method reference: cannot find matching method concat in java.lang.String
             --> BadUnboundMRef.java:3:42
              |
            3 |     Function<String, String> f = String::concat;
              |                                          ^^^^^^
              |
              = help: verify the method parameter types and static vs. instance receiver match `java.util.function.Function<java.lang.String, java.lang.String>`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn overload_inherited_overloads_none_applicable() {
    assert_error_exact(
        "BadInheritedOverload.java",
        indoc! {"
            class Base {
                void accept(int x) {}
            }
            public class BadInheritedOverload extends Base {
                void accept(String s) {}
                void m() {
                    accept(true);
                    accept(1, 2);
                }
            }
        "},
        indoc! {"
            BadInheritedOverload.java:7: error: no suitable method found for accept(boolean)
                    accept(true);
                    ^
            BadInheritedOverload.java:8: error: no suitable method found for accept(int, int)
                    accept(1, 2);
                    ^
            2 errors
        "},
        indoc! {"
            error[J0220]: cannot apply `accept(boolean)` to any overload
             --> BadInheritedOverload.java:7:9
              |
            7 |         accept(true);
              |         ^^^^^^
              |
              = note: candidate `accept(java.lang.String)` is not applicable: argument #1 mismatch (`boolean` cannot be converted to `java.lang.String`)
              = note: candidate `accept(int)` is not applicable: argument #1 mismatch (`boolean` cannot be converted to `int`)
              = help: available overloads: `accept(java.lang.String)`, `accept(int)`

            error[J0220]: cannot apply `accept(int, int)` to any overload
             --> BadInheritedOverload.java:8:9
              |
            8 |         accept(1, 2);
              |         ^^^^^^
              |
              = note: candidate `accept(java.lang.String)` is not applicable: actual and formal argument lists differ in length (expected 1, found 2)
              = note: candidate `accept(int)` is not applicable: actual and formal argument lists differ in length (expected 1, found 2)
              = help: available overloads: `accept(java.lang.String)`, `accept(int)`

            error: aborting due to 2 previous errors
        "},
    );
}
