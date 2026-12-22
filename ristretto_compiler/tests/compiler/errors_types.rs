//! Type mismatch, conversion, numeric bound, and operator typing error tests
//! (`J0200` / `DiagnosticCode::TYPE_MISMATCH`) with complete exact multi-line verification of
//! BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::assert_error_exact;
use indoc::indoc;

#[test]
fn type_incompatible_assignment_and_field_init() {
    assert_error_exact(
        "Mismatch.java",
        indoc! {r#"
            public class Mismatch {
                int x = "nope";
            }
        "#},
        indoc! {r#"
            Mismatch.java:2: error: incompatible types: java.lang.String cannot be converted to int
                int x = "nope";
                        ^
            1 error
        "#},
        indoc! {r#"
            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> Mismatch.java:2:13
              |
            2 |     int x = "nope";
              |             ^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            2 |     int x = Integer.parseInt("nope");
              |             +++++++++++++++++      +

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn type_var_null_void_and_missing_initializer() {
    assert_error_exact(
        "BadVar.java",
        indoc! {"
            public class BadVar {
                void v() {}
                void m() {
                    var a = null;
                    var b = v();
                    var c;
                }
            }
        "},
        indoc! {"
            BadVar.java:4: error: cannot infer type for local variable initialized to null or void
                    var a = null;
                        ^
            BadVar.java:5: error: cannot infer type for local variable initialized to null or void
                    var b = v();
                        ^
            BadVar.java:6: error: cannot use 'var' on variable without initializer
                    var c;
                        ^
            3 errors
        "},
        indoc! {"
            error[J0200]: cannot infer type for local variable initialized to null or void
             --> BadVar.java:4:13
              |
            4 |         var a = null;
              |             ^
              |
              = help: specify an explicit type instead of `var` (e.g., `String x = null;`)

            error[J0200]: cannot infer type for local variable initialized to null or void
             --> BadVar.java:5:13
              |
            5 |         var b = v();
              |             ^
              |
              = help: specify an explicit type instead of `var` (e.g., `String x = null;`)

            error[J0200]: cannot use 'var' on variable without initializer
             --> BadVar.java:6:13
              |
            6 |         var c;
              |             ^
              |
              = help: add an initializer expression (`var x = ...;`) or declare an explicit type

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn type_for_each_element_mismatch_and_non_iterable() {
    assert_error_exact(
        "BadForEach.java",
        indoc! {r#"
            public class BadForEach {
                void m(String[] arr) {
                    for (int x : arr) {}
                    for (int y : 42) {}
                    for (Object z : "str") {}
                }
            }
        "#},
        indoc! {r#"
            BadForEach.java:3: error: incompatible types: java.lang.String cannot be converted to int
                    for (int x : arr) {}
                    ^
            BadForEach.java:4: error: for-each not applicable to expression type int
                    for (int y : 42) {}
                                 ^
            BadForEach.java:5: error: for-each not applicable to expression type java.lang.String
                    for (Object z : "str") {}
                                    ^
            3 errors
        "#},
        indoc! {r#"
            error[J0200]: incompatible types: java.lang.String cannot be converted to int
             --> BadForEach.java:3:9
              |
            3 |         for (int x : arr) {}
              |         ^^^^^^^^^^^^^^^^^^^^
              |
              = help: change the loop variable type to `java.lang.String` (or `var`)

            error[J0200]: for-each not applicable to expression type int
             --> BadForEach.java:4:22
              |
            4 |         for (int y : 42) {}
              |                      ^^
              |
              = help: enhanced `for` loops require an array or a type implementing `java.lang.Iterable`

            error[J0200]: for-each not applicable to expression type java.lang.String
             --> BadForEach.java:5:25
              |
            5 |         for (Object z : "str") {}
              |                         ^^^^^
              |
              = help: enhanced `for` loops require an array or a type implementing `java.lang.Iterable`

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn type_try_with_resources_non_autocloseable() {
    assert_error_exact(
        "BadTwr.java",
        indoc! {r#"
            public class BadTwr {
                void m() {
                    final String s = "x";
                    try (String a = "a") {}
                    try (s) {}
                }
            }
        "#},
        indoc! {r#"
            BadTwr.java:4: error: incompatible types: try-with-resources not applicable to variable type java.lang.String
                    try (String a = "a") {}
                                ^
            BadTwr.java:5: error: incompatible types: try-with-resources not applicable to expression type java.lang.String
                    try (s) {}
                         ^
            2 errors
        "#},
        indoc! {r#"
            error[J0200]: incompatible types: try-with-resources not applicable to variable type java.lang.String
             --> BadTwr.java:4:21
              |
            4 |         try (String a = "a") {}
              |                     ^
              |
              = help: try-with-resources variables must implement `java.lang.AutoCloseable`

            error[J0200]: incompatible types: try-with-resources not applicable to expression type java.lang.String
             --> BadTwr.java:5:14
              |
            5 |         try (s) {}
              |              ^
              |
              = help: try-with-resources expressions must implement `java.lang.AutoCloseable`

            error: aborting due to 2 previous errors
        "#},
    );
}

#[test]
fn type_catch_and_throw_non_throwable() {
    assert_error_exact(
        "BadThrow.java",
        indoc! {r#"
            public class BadThrow {
                void m() {
                    try {
                    } catch (String e) {
                    }
                    try {
                    } catch (RuntimeException | String e) {
                    }
                    throw "boom";
                }
            }
        "#},
        indoc! {r#"
            BadThrow.java:4: error: incompatible types: java.lang.String cannot be converted to Throwable
                    } catch (String e) {
                      ^
            BadThrow.java:7: error: incompatible types: java.lang.String cannot be converted to Throwable
                    } catch (RuntimeException | String e) {
                      ^
            BadThrow.java:9: error: incompatible types: java.lang.String cannot be converted to Throwable
                    throw "boom";
                          ^
            3 errors
        "#},
        indoc! {r#"
            error[J0200]: incompatible types: java.lang.String cannot be converted to Throwable
             --> BadThrow.java:4:11
              |
            4 | /         } catch (String e) {
            5 | |         }
              | |_________^
              |
              = help: `catch` parameters must be subclasses of `java.lang.Throwable`

            error[J0200]: incompatible types: java.lang.String cannot be converted to Throwable
             --> BadThrow.java:7:11
              |
            7 | /         } catch (RuntimeException | String e) {
            8 | |         }
              | |_________^
              |
              = help: `catch` parameters must be subclasses of `java.lang.Throwable`

            error[J0200]: incompatible types: java.lang.String cannot be converted to Throwable
             --> BadThrow.java:9:15
              |
            9 |         throw "boom";
              |               ^^^^^^
              |
              = help: only instances of `java.lang.Throwable` (e.g., `Exception` or `Error`) can be thrown

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn type_synchronized_return_and_void_violations() {
    assert_error_exact(
        "BadStmts.java",
        indoc! {"
            public class BadStmts {
                void v() {}
                void f() {
                    synchronized (42) {}
                    assert true : v();
                    int x = 0;
                    x = v();
                    return 1;
                }
                int g() {
                    return;
                }
            }
        "},
        indoc! {"
            BadStmts.java:4: error: unexpected type: required reference, found int
                    synchronized (42) {}
                                  ^
            BadStmts.java:5: error: 'void' type not allowed here
                    assert true : v();
                                  ^
            BadStmts.java:7: error: incompatible types: void cannot be converted to int
                    x = v();
                        ^
            BadStmts.java:8: error: incompatible types: unexpected return value
                    return 1;
                    ^
            BadStmts.java:11: error: incompatible types: missing return value
                    return;
                    ^
            5 errors
        "},
        indoc! {"
            error[J0200]: unexpected type: required reference, found int
             --> BadStmts.java:4:23
              |
            4 |         synchronized (42) {}
              |                       ^^
              |
              = help: `synchronized` requires an object reference lock, not a primitive value

            error[J0200]: 'void' type not allowed here
             --> BadStmts.java:5:23
              |
            5 |         assert true : v();
              |                       ^^^
              |
              = help: the assertion detail expression must produce a value

            error[J0210]: incompatible types: required `int`, provided `void`
             --> BadStmts.java:7:13
              |
            7 |         x = v();
              |             ^^^
              |
              = help: a `void` expression does not produce a value

            error[J0200]: incompatible types: unexpected return value
             --> BadStmts.java:8:9
              |
            8 |         return 1;
              |         ^^^^^^^^^
              |
              = help: remove the returned value, or change the method's return type from `void`

            error[J0200]: incompatible types: missing return value
              --> BadStmts.java:11:9
               |
            11 |         return;
               |         ^^^^^^^
               |
               = help: return a value of type `int`

            error: aborting due to 5 previous errors
        "},
    );
}

#[test]
fn type_compound_assign_void_not_allowed() {
    assert_error_exact(
        "VoidAssign.java",
        indoc! {"
            public class VoidAssign {
                void v() {}
                void m() {
                    int x = 1;
                    x += v();
                }
            }
        "},
        indoc! {"
            VoidAssign.java:5: error: 'void' type not allowed here
                    x += v();
                         ^
            1 error
        "},
        indoc! {"
            error[J0200]: 'void' type not allowed here
             --> VoidAssign.java:5:14
              |
            5 |         x += v();
              |              ^^^
              |
              = help: a `void` expression does not produce a value to assign

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn type_array_dim_index_and_non_array_access() {
    assert_error_exact(
        "BadArray.java",
        indoc! {r#"
            public class BadArray {
                void m() {
                    int[] a = new int["3"];
                    int b = a["0"];
                    int x = 1;
                    int c = x[0];
                }
            }
        "#},
        indoc! {r#"
            BadArray.java:3: error: incompatible types: java.lang.String cannot be converted to int
                    int[] a = new int["3"];
                                      ^
            BadArray.java:4: error: incompatible types: java.lang.String cannot be converted to int
                    int b = a["0"];
                              ^
            BadArray.java:6: error: array required, but int found
                    int c = x[0];
                            ^
            3 errors
        "#},
        indoc! {r#"
            error[J0200]: incompatible types: java.lang.String cannot be converted to int
             --> BadArray.java:3:27
              |
            3 |         int[] a = new int["3"];
              |                           ^^^
              |
              = help: array dimensions must have type `int` (or `byte`/`short`/`char`)

            error[J0200]: incompatible types: java.lang.String cannot be converted to int
             --> BadArray.java:4:19
              |
            4 |         int b = a["0"];
              |                   ^^^
              |
              = help: array indices must have type `int` (or `byte`/`short`/`char`)

            error[J0200]: array required, but int found
             --> BadArray.java:6:17
              |
            6 |         int c = x[0];
              |                 ^
              |
              = help: indexing with `[...]` only works on arrays (for `List`/`Map`, use `.get(...)`)

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn type_illegal_casts_and_abstract_instantiation() {
    assert_error_exact(
        "BadCast.java",
        indoc! {r#"
            public class BadCast {
                abstract static class Abs {}
                void m() {
                    int a = (int) "hi";
                    boolean b = (boolean) 1;
                    Abs c = new Abs();
                }
            }
        "#},
        indoc! {r#"
            BadCast.java:4: error: incompatible types: java.lang.String cannot be converted to int
                    int a = (int) "hi";
                            ^
            BadCast.java:5: error: incompatible types: int cannot be converted to boolean
                    boolean b = (boolean) 1;
                                ^
            BadCast.java:6: error: Abs is abstract; cannot be instantiated
                    Abs c = new Abs();
                            ^
            3 errors
        "#},
        indoc! {r#"
            error[J0200]: incompatible types: java.lang.String cannot be converted to int
             --> BadCast.java:4:17
              |
            4 |         int a = (int) "hi";
              |                 ^^^^^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`

            error[J0200]: incompatible types: int cannot be converted to boolean
             --> BadCast.java:5:21
              |
            5 |         boolean b = (boolean) 1;
              |                     ^^^^^^^^^^^
              |
              = help: Java does not implicitly convert values to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)

            error[J0200]: Abs is abstract; cannot be instantiated
             --> BadCast.java:6:17
              |
            6 |         Abs c = new Abs();
              |                 ^^^^^^^^^
             ::: BadCast.java:2:27
              |
            2 |     abstract static class Abs {}
              |                           --- abstract class declared here
              |
              = help: instantiate a concrete subclass of `Abs` or provide an anonymous class body `{ ... }`

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn type_numeric_literal_overflow_boundaries() {
    assert_error_exact(
        "NumOverflow.java",
        indoc! {"
            public class NumOverflow {
                int a = 2147483648;
                int b = -2147483649;
                long c = 9223372036854775808L;
                long d = -9223372036854775809L;
                float e = 1e40f;
                double f = 1e309;
            }
        "},
        indoc! {"
            NumOverflow.java:2: error: integer number too large: 2147483648
                int a = 2147483648;
                        ^
            NumOverflow.java:3: error: integer number too large: -2147483649
                int b = -2147483649;
                        ^
            NumOverflow.java:4: error: integer number too large: 9223372036854775808L
                long c = 9223372036854775808L;
                         ^
            NumOverflow.java:5: error: integer number too large: -9223372036854775809L
                long d = -9223372036854775809L;
                         ^
            NumOverflow.java:6: error: floating-point number too large: 1e40f
                float e = 1e40f;
                          ^
            NumOverflow.java:7: error: floating-point number too large: 1e309
                double f = 1e309;
                           ^
            6 errors
        "},
        indoc! {"
            error[J0200]: integer number too large: 2147483648
             --> NumOverflow.java:2:13
              |
            2 |     int a = 2147483648;
              |             ^^^^^^^^^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error[J0200]: integer number too large: -2147483649
             --> NumOverflow.java:3:13
              |
            3 |     int b = -2147483649;
              |             ^^^^^^^^^^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error[J0200]: integer number too large: 9223372036854775808L
             --> NumOverflow.java:4:14
              |
            4 |     long c = 9223372036854775808L;
              |              ^^^^^^^^^^^^^^^^^^^^
              |
              = help: `long` literals must be in the range `-9223372036854775808L`..`9223372036854775807L` (or use `BigInteger`)

            error[J0200]: integer number too large: -9223372036854775809L
             --> NumOverflow.java:5:14
              |
            5 |     long d = -9223372036854775809L;
              |              ^^^^^^^^^^^^^^^^^^^^^
              |
              = help: `long` literals must be in the range `-9223372036854775808L`..`9223372036854775807L` (or use `BigInteger`)

            error[J0200]: floating-point number too large: 1e40f
             --> NumOverflow.java:6:15
              |
            6 |     float e = 1e40f;
              |               ^^^^^
              |
              = help: use a `double` literal (remove the `f` suffix) or a value within `Float` range

            error[J0200]: floating-point number too large: 1e309
             --> NumOverflow.java:7:16
              |
            7 |     double f = 1e309;
              |                ^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error: aborting due to 6 previous errors
        "},
    );
}

#[test]
fn type_unary_operator_errors() {
    assert_error_exact(
        "BadUnary.java",
        indoc! {"
            public class BadUnary {
                void m() {
                    boolean a = !1;
                    int b = ~1.5;
                    int c = +true;
                    boolean f = true;
                    f++;
                }
            }
        "},
        indoc! {"
            BadUnary.java:3: error: bad operand type int for unary operator '!'
                    boolean a = !1;
                                ^
            BadUnary.java:4: error: bad operand type double for unary operator '~'
                    int b = ~1.5;
                            ^
            BadUnary.java:5: error: bad operand type boolean for unary operator
                    int c = +true;
                            ^
            BadUnary.java:7: error: bad operand type boolean for increment/decrement
                    f++;
                    ^
            4 errors
        "},
        indoc! {"
            error[J0200]: bad operand type int for unary operator '!'
             --> BadUnary.java:3:21
              |
            3 |         boolean a = !1;
              |                     ^^
              |
              = help: logical negation `!` requires a `boolean` operand (compare explicitly, e.g., `x == 0` or `obj == null`)

            error[J0200]: bad operand type double for unary operator '~'
             --> BadUnary.java:4:17
              |
            4 |         int b = ~1.5;
              |                 ^^^^
              |
              = help: bitwise complement `~` requires an integral operand (`byte`, `short`, `char`, `int`, or `long`)

            error[J0200]: bad operand type boolean for unary operator
             --> BadUnary.java:5:17
              |
            5 |         int c = +true;
              |                 ^^^^^
              |
              = help: unary `+` and `-` require a numeric operand

            error[J0200]: bad operand type boolean for increment/decrement
             --> BadUnary.java:7:9
              |
            7 |         f++;
              |         ^^^
              |
              = help: `++` and `--` require a numeric variable

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn type_binary_operator_errors() {
    assert_error_exact(
        "BadBinary.java",
        indoc! {r#"
            public class BadBinary {
                void m() {
                    boolean a = 1 && 2;
                    boolean b = 1 == "x";
                    boolean c = "a" < "b";
                    int d = 1.5 << 1;
                    int e = 1.5 & 2;
                    int f = "a" - "b";
                }
            }
        "#},
        indoc! {r#"
            BadBinary.java:3: error: bad operand types for binary operator: int, int
                    boolean a = 1 && 2;
                                ^
            BadBinary.java:4: error: incomparable types: int and java.lang.String
                    boolean b = 1 == "x";
                                ^
            BadBinary.java:5: error: bad operand types for comparison: java.lang.String, java.lang.String
                    boolean c = "a" < "b";
                                ^
            BadBinary.java:6: error: bad operand types for shift operator: double, int
                    int d = 1.5 << 1;
                            ^
            BadBinary.java:7: error: bad operand types for bitwise operator: double, int
                    int e = 1.5 & 2;
                            ^
            BadBinary.java:8: error: bad operand types for arithmetic operator: java.lang.String, java.lang.String
                    int f = "a" - "b";
                            ^
            6 errors
        "#},
        indoc! {r#"
            error[J0200]: bad operand types for binary operator: int, int
             --> BadBinary.java:3:21
              |
            3 |         boolean a = 1 && 2;
              |                     ^^^^^^
              |
              = help: logical `&&` and `||` require `boolean` operands on both sides

            error[J0200]: incomparable types: int and java.lang.String
             --> BadBinary.java:4:21
              |
            4 |         boolean b = 1 == "x";
              |                     ^^^^^^^^
              |
              = help: convert both operands to the same type (e.g., `String.valueOf(...)` or `Integer.parseInt(...)`) and compare `String`s with `.equals(...)`

            error[J0200]: bad operand types for comparison: java.lang.String, java.lang.String
             --> BadBinary.java:5:21
              |
            5 |         boolean c = "a" < "b";
              |                     ^^^^^^^^^
              |
              = help: relational operators (`<`, `<=`, `>`, `>=`) only work on numeric types; use `.compareTo(...)` for `Comparable` objects

            error[J0200]: bad operand types for shift operator: double, int
             --> BadBinary.java:6:17
              |
            6 |         int d = 1.5 << 1;
              |                 ^^^^^^^^
              |
              = help: shift operators (`<<`, `>>`, `>>>`) require integral operands (`byte`, `short`, `char`, `int`, or `long`)

            error[J0200]: bad operand types for bitwise operator: double, int
             --> BadBinary.java:7:17
              |
            7 |         int e = 1.5 & 2;
              |                 ^^^^^^^
              |
              = help: bitwise `&`, `|`, and `^` require either two integral operands or two `boolean` operands

            error[J0200]: bad operand types for arithmetic operator: java.lang.String, java.lang.String
             --> BadBinary.java:8:17
              |
            8 |         int f = "a" - "b";
              |                 ^^^^^^^^^
              |
              = help: arithmetic operators require numeric operands on both sides

            error: aborting due to 6 previous errors
        "#},
    );
}

#[test]
fn type_dereferencing_primitive_void_and_null() {
    assert_error_exact(
        "DerefBad.java",
        indoc! {"
            public class DerefBad {
                void v() {}
                void m(int i, boolean b) {
                    i.toString();
                    b.hashCode();
                    v().toString();
                    null.toString();
                }
            }
        "},
        indoc! {"
            DerefBad.java:4: error: int cannot be dereferenced
                    i.toString();
                    ^
            DerefBad.java:5: error: boolean cannot be dereferenced
                    b.hashCode();
                    ^
            DerefBad.java:6: error: void cannot be dereferenced
                    v().toString();
                    ^
            DerefBad.java:7: error: <null> cannot be dereferenced
                    null.toString();
                    ^
            4 errors
        "},
        indoc! {"
            error[J0200]: int cannot be dereferenced
             --> DerefBad.java:4:9
              |
            4 |         i.toString();
              |         ^
              |
              = help: primitive type `int` has no methods; use a static helper (e.g., `String.valueOf(...)`) or its wrapper class

            error[J0200]: boolean cannot be dereferenced
             --> DerefBad.java:5:9
              |
            5 |         b.hashCode();
              |         ^
              |
              = help: primitive type `boolean` has no methods; use a static helper (e.g., `String.valueOf(...)`) or its wrapper class

            error[J0200]: void cannot be dereferenced
             --> DerefBad.java:6:9
              |
            6 |         v().toString();
              |         ^^^
              |
              = help: cannot invoke a method on `null` or `void`

            error[J0200]: <null> cannot be dereferenced
             --> DerefBad.java:7:9
              |
            7 |         null.toString();
              |         ^^^^
              |
              = help: cannot invoke a method on `null` or `void`

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn type_hex_octal_binary_overflow_and_narrowing_bounds() {
    assert_error_exact(
        "RadixBounds.java",
        indoc! {"
            public class RadixBounds {
                int a = 0x1_0000_0000;
                int b = 040000000000;
                long c = 0x1_0000_0000_0000_0000L;
                byte d = 128;
                byte e = -129;
                short f = 32768;
                char g = -1;
            }
        "},
        indoc! {"
            RadixBounds.java:2: error: integer number too large: 0x1_0000_0000
                int a = 0x1_0000_0000;
                        ^
            RadixBounds.java:3: error: integer number too large: 040000000000
                int b = 040000000000;
                        ^
            RadixBounds.java:4: error: integer number too large: 0x1_0000_0000_0000_0000L
                long c = 0x1_0000_0000_0000_0000L;
                         ^
            RadixBounds.java:5: error: incompatible types: int cannot be converted to byte
                byte d = 128;
                         ^
            RadixBounds.java:6: error: incompatible types: int cannot be converted to byte
                byte e = -129;
                         ^
            RadixBounds.java:7: error: incompatible types: int cannot be converted to short
                short f = 32768;
                          ^
            RadixBounds.java:8: error: incompatible types: int cannot be converted to char
                char g = -1;
                         ^
            7 errors
        "},
        indoc! {"
            error[J0200]: integer number too large: 0x1_0000_0000
             --> RadixBounds.java:2:13
              |
            2 |     int a = 0x1_0000_0000;
              |             ^^^^^^^^^^^^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error[J0200]: integer number too large: 040000000000
             --> RadixBounds.java:3:13
              |
            3 |     int b = 040000000000;
              |             ^^^^^^^^^^^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error[J0200]: integer number too large: 0x1_0000_0000_0000_0000L
             --> RadixBounds.java:4:14
              |
            4 |     long c = 0x1_0000_0000_0000_0000L;
              |              ^^^^^^^^^^^^^^^^^^^^^^^^
              |
              = help: `long` literals must be in the range `-9223372036854775808L`..`9223372036854775807L` (or use `BigInteger`)

            error[J0210]: incompatible types: required `byte`, provided `int`
             --> RadixBounds.java:5:14
              |
            5 |     byte d = 128;
              |              ^^^
              |
              = help: converting `int` to `byte` may lose precision; cast explicitly if intended: `(byte) ...`
            5 |     byte d = (byte) 128;
              |              +++++++

            error[J0210]: incompatible types: required `byte`, provided `int`
             --> RadixBounds.java:6:14
              |
            6 |     byte e = -129;
              |              ^^^^
              |
              = help: converting `int` to `byte` may lose precision; cast explicitly if intended: `(byte) ...`
            6 |     byte e = (byte) -129;
              |              +++++++

            error[J0210]: incompatible types: required `short`, provided `int`
             --> RadixBounds.java:7:15
              |
            7 |     short f = 32768;
              |               ^^^^^
              |
              = help: converting `int` to `short` may lose precision; cast explicitly if intended: `(short) ...`
            7 |     short f = (short) 32768;
              |               ++++++++

            error[J0210]: incompatible types: required `char`, provided `int`
             --> RadixBounds.java:8:14
              |
            8 |     char g = -1;
              |              ^^
              |
              = help: converting `int` to `char` may lose precision; cast explicitly if intended: `(char) ...`
            8 |     char g = (char) -1;
              |              +++++++

            error: aborting due to 7 previous errors
        "},
    );
}

#[test]
fn type_non_lvalue_and_non_boolean_conditions() {
    assert_error_exact(
        "BadCondLval.java",
        indoc! {r#"
            public class BadCondLval {
                void m() {
                    (1 + 2) = 3;
                    if (1) {}
                    while ("no") {}
                    int k = 42 ? 1 : 2;
                }
            }
        "#},
        indoc! {r#"
            BadCondLval.java:3: error: unexpected type: required variable, found value
                    (1 + 2) = 3;
                    ^
            BadCondLval.java:4: error: incompatible types: int cannot be converted to boolean
                    if (1) {}
                        ^
            BadCondLval.java:5: error: incompatible types: java.lang.String cannot be converted to boolean
                    while ("no") {}
                           ^
            BadCondLval.java:6: error: incompatible types: int cannot be converted to boolean
                    int k = 42 ? 1 : 2;
                            ^
            4 errors
        "#},
        indoc! {r#"
            error[J0200]: unexpected type: required variable, found value
             --> BadCondLval.java:3:9
              |
            3 |         (1 + 2) = 3;
              |         ^^^^^^^
              |
              = help: the left-hand side of an assignment must be a variable, field, or array element

            error[J0210]: incompatible types: required `boolean`, provided `int`
             --> BadCondLval.java:4:13
              |
            4 |         if (1) {}
              |             ^
              |
              = help: conditions must evaluate to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)

            error[J0210]: incompatible types: required `boolean`, provided `java.lang.String`
             --> BadCondLval.java:5:16
              |
            5 |         while ("no") {}
              |                ^^^^
              |
              = help: conditions must evaluate to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)

            error[J0210]: incompatible types: required `boolean`, provided `int`
             --> BadCondLval.java:6:17
              |
            6 |         int k = 42 ? 1 : 2;
              |                 ^^
              |
              = help: conditions must evaluate to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)

            error: aborting due to 4 previous errors
        "#},
    );
}

#[test]
fn type_unary_plus_minus_on_non_numeric_types() {
    assert_error_exact(
        "BadUnaryPlusMinus.java",
        indoc! {"
            public class BadUnaryPlusMinus {
                void m(boolean b, String s) {
                    int a = +b;
                    int c = -s;
                }
            }
        "},
        indoc! {"
            BadUnaryPlusMinus.java:3: error: bad operand type boolean for unary operator
                    int a = +b;
                            ^
            BadUnaryPlusMinus.java:4: error: bad operand type java.lang.String for unary operator
                    int c = -s;
                            ^
            2 errors
        "},
        indoc! {"
            error[J0200]: bad operand type boolean for unary operator
             --> BadUnaryPlusMinus.java:3:17
              |
            3 |         int a = +b;
              |                 ^^
              |
              = help: unary `+` and `-` require a numeric operand

            error[J0200]: bad operand type java.lang.String for unary operator
             --> BadUnaryPlusMinus.java:4:17
              |
            4 |         int c = -s;
              |                 ^^
              |
              = help: unary `+` and `-` require a numeric operand

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn type_assert_non_boolean_condition_and_void_detail_message() {
    assert_error_exact(
        "BadAssert.java",
        indoc! {"
            public class BadAssert {
                void noop() {}
                void m() {
                    assert 42;
                    assert true : noop();
                }
            }
        "},
        indoc! {"
            BadAssert.java:4: error: incompatible types: int cannot be converted to boolean
                    assert 42;
                           ^
            BadAssert.java:5: error: 'void' type not allowed here
                    assert true : noop();
                                  ^
            2 errors
        "},
        indoc! {"
            error[J0210]: incompatible types: required `boolean`, provided `int`
             --> BadAssert.java:4:16
              |
            4 |         assert 42;
              |                ^^
              |
              = help: conditions must evaluate to `boolean`; compare values explicitly (e.g., `x != 0` or `obj != null`)

            error[J0200]: 'void' type not allowed here
             --> BadAssert.java:5:23
              |
            5 |         assert true : noop();
              |                       ^^^^^^
              |
              = help: the assertion detail expression must produce a value

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn type_try_with_resources_expression_and_multi_catch_non_throwable() {
    assert_error_exact(
        "BadTwrExprMultiCatch.java",
        indoc! {r#"
            public class BadTwrExprMultiCatch {
                void m() {
                    final String s = "notCloseable";
                    try (s) {
                    }
                    try {
                    } catch (RuntimeException | String e) {
                    }
                }
            }
        "#},
        indoc! {"
            BadTwrExprMultiCatch.java:4: error: incompatible types: try-with-resources not applicable to expression type java.lang.String
                    try (s) {
                         ^
            BadTwrExprMultiCatch.java:7: error: incompatible types: java.lang.String cannot be converted to Throwable
                    } catch (RuntimeException | String e) {
                      ^
            2 errors
        "},
        indoc! {"
            error[J0200]: incompatible types: try-with-resources not applicable to expression type java.lang.String
             --> BadTwrExprMultiCatch.java:4:14
              |
            4 |         try (s) {
              |              ^
              |
              = help: try-with-resources expressions must implement `java.lang.AutoCloseable`

            error[J0200]: incompatible types: java.lang.String cannot be converted to Throwable
             --> BadTwrExprMultiCatch.java:7:11
              |
            7 | /         } catch (RuntimeException | String e) {
            8 | |         }
              | |_________^
              |
              = help: `catch` parameters must be subclasses of `java.lang.Throwable`

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn type_instantiate_interface_and_abstract_class() {
    assert_error_exact(
        "BadNewAbs.java",
        indoc! {"
            abstract class Abs {}
            public class BadNewAbs {
                void m() {
                    Object a = new Abs();
                    Object b = new Runnable();
                }
            }
        "},
        indoc! {"
            BadNewAbs.java:4: error: Abs is abstract; cannot be instantiated
                    Object a = new Abs();
                               ^
            BadNewAbs.java:5: error: Runnable is abstract; cannot be instantiated
                    Object b = new Runnable();
                               ^
            2 errors
        "},
        indoc! {"
            error[J0200]: Abs is abstract; cannot be instantiated
             --> BadNewAbs.java:4:20
              |
            4 |         Object a = new Abs();
              |                    ^^^^^^^^^
             ::: BadNewAbs.java:1:16
              |
            1 | abstract class Abs {}
              |                --- abstract class declared here
              |
              = help: instantiate a concrete subclass of `Abs` or provide an anonymous class body `{ ... }`

            error[J0200]: Runnable is abstract; cannot be instantiated
             --> BadNewAbs.java:5:20
              |
            5 |         Object b = new Runnable();
              |                    ^^^^^^^^^^^^^^
              |
              = help: instantiate a concrete subclass of `Runnable` or provide an anonymous class body `{ ... }`

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn type_array_initializer_and_switch_expr_and_ternary_mismatches() {
    assert_error_exact(
        "BadCompoundTypes.java",
        indoc! {r#"
            public class BadCompoundTypes {
                void m(boolean b, int n) {
                    int[] arr = { 1, "bad" };
                    int x = b ? "bad" : "worse";
                    int y = switch (n) {
                        case 1 -> "bad";
                        default -> 2;
                    };
                }
            }
        "#},
        indoc! {r#"
            BadCompoundTypes.java:3: error: incompatible types: java.lang.String cannot be converted to int
                    int[] arr = { 1, "bad" };
                                     ^
            BadCompoundTypes.java:4: error: incompatible types: java.lang.String cannot be converted to int
                    int x = b ? "bad" : "worse";
                            ^
            BadCompoundTypes.java:6: error: incompatible types: java.lang.String cannot be converted to int
                        case 1 -> "bad";
                                  ^
            3 errors
        "#},
        indoc! {r#"
            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> BadCompoundTypes.java:3:26
              |
            3 |         int[] arr = { 1, "bad" };
              |                          ^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            3 |         int[] arr = { 1, Integer.parseInt("bad") };
              |                          +++++++++++++++++     +

            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> BadCompoundTypes.java:4:17
              |
            4 |         int x = b ? "bad" : "worse";
              |                 ^^^^^^^^^^^^^^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            4 |         int x = Integer.parseInt(b ? "bad" : "worse");
              |                 +++++++++++++++++                   +

            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> BadCompoundTypes.java:6:23
              |
            6 |             case 1 -> "bad";
              |                       ^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            6 |             case 1 -> Integer.parseInt("bad");
              |                       +++++++++++++++++     +

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn type_return_value_in_constructor_and_missing_value_in_methods() {
    assert_error_exact(
        "BadRetMore.java",
        indoc! {r#"
            public class BadRetMore {
                BadRetMore() {
                    return 1;
                }
                String s() {
                    return;
                }
                int n() {
                    return "wrong";
                }
            }
        "#},
        indoc! {r#"
            BadRetMore.java:3: error: incompatible types: unexpected return value
                    return 1;
                    ^
            BadRetMore.java:6: error: incompatible types: missing return value
                    return;
                    ^
            BadRetMore.java:9: error: incompatible types: java.lang.String cannot be converted to int
                    return "wrong";
                           ^
            3 errors
        "#},
        indoc! {r#"
            error[J0200]: incompatible types: unexpected return value
             --> BadRetMore.java:3:9
              |
            3 |         return 1;
              |         ^^^^^^^^^
              |
              = help: remove the returned value, or change the method's return type from `void`

            error[J0200]: incompatible types: missing return value
             --> BadRetMore.java:6:9
              |
            6 |         return;
              |         ^^^^^^^
              |
              = help: return a value of type `java.lang.String`

            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> BadRetMore.java:9:16
              |
            9 |         return "wrong";
              |                ^^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            9 |         return Integer.parseInt("wrong");
              |                +++++++++++++++++       +

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn type_non_lvalue_array_length_and_call_target() {
    assert_error_exact(
        "BadLvalueMore.java",
        indoc! {"
            public class BadLvalueMore {
                int foo() { return 1; }
                void m(int[] arr) {
                    arr.length = 5;
                    foo() = 2;
                    (1 + 2) = 3;
                }
            }
        "},
        indoc! {"
            BadLvalueMore.java:4: error: cannot assign a value to final variable length
                    arr.length = 5;
                    ^
            BadLvalueMore.java:5: error: unexpected type: required variable, found value
                    foo() = 2;
                    ^
            BadLvalueMore.java:6: error: unexpected type: required variable, found value
                    (1 + 2) = 3;
                    ^
            3 errors
        "},
        indoc! {"
            error[J0300]: cannot assign a value to final variable length
             --> BadLvalueMore.java:4:9
              |
            4 |         arr.length = 5;
              |         ^^^^^^^^^^
              |
              = help: an array's `length` is fixed at creation; allocate a new array (e.g., `Arrays.copyOf(...)`) to resize it

            error[J0200]: unexpected type: required variable, found value
             --> BadLvalueMore.java:5:9
              |
            5 |         foo() = 2;
              |         ^^^^^
              |
              = help: the left-hand side of an assignment must be a variable, field, or array element

            error[J0200]: unexpected type: required variable, found value
             --> BadLvalueMore.java:6:9
              |
            6 |         (1 + 2) = 3;
              |         ^^^^^^^
              |
              = help: the left-hand side of an assignment must be a variable, field, or array element

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn guidance_tailored_type_conversion_and_generic_invariance_hints() {
    assert_error_exact(
        "TypeHints.java",
        indoc! {r#"
            import java.util.List;
            public class TypeHints {
                List<int> badPrim;
                void m(List<String> strs) {
                    int a = "42";
                    String b = 123;
                    int c = 3.14;
                    int d = null;
                    List<Object> objs = strs;
                }
            }
        "#},
        indoc! {r#"
            TypeHints.java:3: error: unexpected type
                List<int> badPrim;
                     ^
              required: reference
              found:    int
            TypeHints.java:5: error: incompatible types: java.lang.String cannot be converted to int
                    int a = "42";
                            ^
            TypeHints.java:6: error: incompatible types: int cannot be converted to java.lang.String
                    String b = 123;
                               ^
            TypeHints.java:7: error: incompatible types: double cannot be converted to int
                    int c = 3.14;
                            ^
            TypeHints.java:8: error: incompatible types: <null> cannot be converted to int
                    int d = null;
                            ^
            TypeHints.java:9: error: incompatible types: java.util.List<java.lang.String> cannot be converted to java.util.List<java.lang.Object>
                    List<Object> objs = strs;
                                        ^
            6 errors
        "#},
        indoc! {r#"
            error[J0212]: primitive type `int` cannot be used as a generic type argument
             --> TypeHints.java:3:10
              |
            3 |     List<int> badPrim;
              |          ^^^
              |
              = note: required: reference
              = note: found:    int
              = help: use the boxed wrapper type `Integer` instead of primitive `int`
            3 |     List<Integer> badPrim;
              |          ~~~~~~~

            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> TypeHints.java:5:17
              |
            5 |         int a = "42";
              |                 ^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            5 |         int a = Integer.parseInt("42");
              |                 +++++++++++++++++    +

            error[J0210]: incompatible types: required `java.lang.String`, provided `int`
             --> TypeHints.java:6:20
              |
            6 |         String b = 123;
              |                    ^^^
              |
              = help: convert the value to a `String` with `String.valueOf(...)` or `.toString()`
            6 |         String b = String.valueOf(123);
              |                    +++++++++++++++   +

            error[J0210]: incompatible types: required `int`, provided `double`
             --> TypeHints.java:7:17
              |
            7 |         int c = 3.14;
              |                 ^^^^
              |
              = help: converting `double` to `int` may lose precision; cast explicitly if intended: `(int) ...`
            7 |         int c = (int) 3.14;
              |                 ++++++

            error[J0210]: incompatible types: required `int`, provided `<null>`
             --> TypeHints.java:8:17
              |
            8 |         int d = null;
              |                 ^^^^
              |
              = help: primitive type `int` cannot hold `null`; use boxed type `Integer` or a default value

            error[J0210]: incompatible types: required `java.util.List<java.lang.Object>`, provided `java.util.List<java.lang.String>`
             --> TypeHints.java:9:29
              |
            9 |         List<Object> objs = strs;
              |                             ^^^^
              |
              = help: generic type arguments are invariant in Java; `java.util.List<java.lang.String>` is not a subtype of `java.util.List<java.lang.Object>` (consider a wildcard such as `? extends ...`)

            error: aborting due to 6 previous errors
        "#},
    );
}
