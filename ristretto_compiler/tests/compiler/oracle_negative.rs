//! Layer 2 differential negative oracle tests: compile-fail cases verified against BOTH host
//! `OpenJDK` 25 `javac` AND exact multi-line `ErrorFormat::Classic` + `ErrorFormat::Annotated` output.

use crate::harness::{assert_both_reject_exact, make_compiler};
use indoc::indoc;
use ristretto_compiler::{ColorMode, Error, ErrorFormat, SourceUnit, SourceVersion};

#[test]
fn oracle_negative_lexical_and_syntax_errors() {
    assert_both_reject_exact(
        "unclosed_string",
        "Unclosed.java",
        indoc! {r#"
            public class Unclosed {
                String s = "unterminated;
            }
        "#},
        SourceVersion::Java25,
        None,
        indoc! {r#"
            Unclosed.java:2: error: unclosed string literal
                String s = "unterminated;
                           ^
            Unclosed.java:2: error: ';' expected
                String s = "unterminated;
                                         ^
            2 errors
        "#},
        indoc! {r#"
            error[J0001]: unclosed string literal
             --> Unclosed.java:2:16
              |
            2 |     String s = "unterminated;
              |                ^^^^^^^^^^^^^^
              |
              = help: close the string literal with `"` on the same line, or use a text block (`"""..."""`) for multi-line strings

            error[J0010]: ';' expected
             --> Unclosed.java:2:30
              |
            2 |     String s = "unterminated;
              |                              ^
              |
              = help: add a `;` to terminate the statement or declaration
            2 |     String s = "unterminated;;
              |                              +

            error: aborting due to 2 previous errors
        "#},
    );

    assert_both_reject_exact(
        "missing_semicolon",
        "MissingSemi.java",
        indoc! {"
            public class MissingSemi {
                int x = 42
            }
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            MissingSemi.java:2: error: ';' expected
                int x = 42
                          ^
            1 error
        "},
        indoc! {"
            error[J0010]: ';' expected
             --> MissingSemi.java:2:15
              |
            2 |     int x = 42
              |               ^
              |
              = help: add a `;` to terminate the statement or declaration
            2 |     int x = 42;
              |               +

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn oracle_negative_version_and_release_ct_sym_gates() {
    assert_both_reject_exact(
        "record_on_release_11",
        "Point.java",
        "public record Point(int x, int y) {}\n",
        SourceVersion::Java11,
        Some(SourceVersion::Java11),
        indoc! {"
            Point.java:1: error: records not supported in -source 11 (use -source 16 or higher)
            public record Point(int x, int y) {}
            ^
            1 error
        "},
        indoc! {"
            error[J0003]: records not supported in -source 11 (use -source 16 or higher)
             --> Point.java:1:1
              |
            1 | public record Point(int x, int y) {}
              | ^^^^^^
              |
              = help: compile with `--release 16` or `-source 16` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "var_on_release_8",
        "UseVar.java",
        indoc! {"
            public class UseVar {
                void m() {
                    var x = 1;
                }
            }
        "},
        SourceVersion::Java8,
        Some(SourceVersion::Java8),
        indoc! {"
            UseVar.java:3: error: local variable type inference ('var') not supported in -source 8 (use -source 10 or higher)
                    var x = 1;
                    ^
            1 error
        "},
        indoc! {"
            error[J0003]: local variable type inference ('var') not supported in -source 8 (use -source 10 or higher)
             --> UseVar.java:3:9
              |
            3 |         var x = 1;
              |         ^^^
              |
              = help: compile with `--release 10` or `-source 10` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "java11_api_on_release_8",
        "NewApi.java",
        indoc! {"
            public class NewApi {
                boolean f(String s) {
                    return s.isBlank();
                }
            }
        "},
        SourceVersion::Java8,
        Some(SourceVersion::Java8),
        indoc! {"
            NewApi.java:3: error: cannot find symbol
                    return s.isBlank();
                             ^
              symbol:   method isBlank()
              location: class java.lang.String
            1 error
        "},
        indoc! {"
            error[J0100]: cannot find symbol
             --> NewApi.java:3:18
              |
            3 |         return s.isBlank();
              |                  ^^^^^^^
              |
              = note: symbol:   method isBlank()
              = note: location: class java.lang.String
              = help: check the method name, receiver type, and visibility for `isBlank`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn oracle_negative_types_symbols_hierarchy_and_flow() {
    assert_both_reject_exact(
        "type_mismatch",
        "Mismatch.java",
        indoc! {r#"
            public class Mismatch {
                int x = "nope";
            }
        "#},
        SourceVersion::Java25,
        None,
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

    assert_both_reject_exact(
        "unresolved_symbol",
        "Unresolved.java",
        indoc! {"
            public class Unresolved {
                void m() {
                    int y = doesNotExist + 1;
                }
            }
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            Unresolved.java:3: error: cannot find symbol
                    int y = doesNotExist + 1;
                            ^
              symbol:   variable doesNotExist
            1 error
        "},
        indoc! {"
            error[J0111]: cannot resolve symbol `doesNotExist`
             --> Unresolved.java:3:17
              |
            3 |         int y = doesNotExist + 1;
              |                 ^^^^^^^^^^^^
              |
              = note: symbol:   variable doesNotExist
              = help: declare `doesNotExist` as a local variable, parameter, or field before using it

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "extend_final",
        "ExtendFinal.java",
        "public class ExtendFinal extends String {}\n",
        SourceVersion::Java25,
        None,
        indoc! {"
            ExtendFinal.java:1: error: cannot inherit from final String
            public class ExtendFinal extends String {}
                         ^
            1 error
        "},
        indoc! {"
            error[J0204]: cannot inherit from final String
             --> ExtendFinal.java:1:14
              |
            1 | public class ExtendFinal extends String {}
              |              ^^^^^^^^^^^
              |
              = help: remove `final` from `String` or use composition instead of inheritance

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "cyclic_inheritance",
        "Cycle.java",
        indoc! {"
            class A extends B {}
            class B extends A {}
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            Cycle.java:1: error: cyclic inheritance involving A
            class A extends B {}
                  ^
            Cycle.java:2: error: cyclic inheritance involving B
            class B extends A {}
                  ^
            2 errors
        "},
        indoc! {"
            error[J0103]: cyclic inheritance involving A
             --> Cycle.java:1:7
              |
            1 | class A extends B {}
              |       ^
             ::: Cycle.java:2:7
              |
            2 | class B extends A {}
              |       - `B` participates in the cycle here
              |
              = note: inheritance cycle: A -> B -> A
              = help: break the inheritance cycle so `A` does not directly or indirectly extend itself

            error[J0103]: cyclic inheritance involving B
             --> Cycle.java:2:7
              |
            2 | class B extends A {}
              |       ^
             ::: Cycle.java:1:7
              |
            1 | class A extends B {}
              |       - `A` participates in the cycle here
              |
              = note: inheritance cycle: B -> A -> B
              = help: break the inheritance cycle so `B` does not directly or indirectly extend itself

            error: aborting due to 2 previous errors
        "},
    );

    assert_both_reject_exact(
        "assign_final_local",
        "FinalLocal.java",
        indoc! {"
            public class FinalLocal {
                void m() {
                    final int x = 1;
                    x = 2;
                }
            }
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            FinalLocal.java:4: error: cannot assign a value to final variable x
                    x = 2;
                    ^
            1 error
        "},
        indoc! {"
            error[J0300]: cannot assign a value to final variable x
             --> FinalLocal.java:4:9
              |
            4 |         x = 2;
              |         ^
             ::: FinalLocal.java:3:19
              |
            3 |         final int x = 1;
              |                   - declared `final` here
              |
              = help: remove `final` from `x` if it needs to be reassigned

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "missing_return",
        "MissingReturn.java",
        indoc! {"
            public class MissingReturn {
                int f(boolean b) {
                    if (b) return 1;
                }
            }
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            MissingReturn.java:4: error: missing return statement
                }
                ^
            1 error
        "},
        indoc! {"
            error[J0320]: missing return statement
             --> MissingReturn.java:4:5
              |
            4 |     }
              |     ^
             ::: MissingReturn.java:2:5
              |
            2 |     int f(boolean b) {
              |     --- expected return value of type `int` because of this return type
              |
              = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "unreachable_stmt",
        "Unreachable.java",
        indoc! {"
            public class Unreachable {
                int f() {
                    return 1;
                    int dead = 2;
                }
            }
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            Unreachable.java:4: error: unreachable statement
                    int dead = 2;
                    ^
            1 error
        "},
        indoc! {"
            error[J0321]: unreachable statement
             --> Unreachable.java:4:9
              |
            4 |         int dead = 2;
              |         ^^^^^^^^^^^^^
             ::: Unreachable.java:3:9
              |
            3 |         return 1;
              |         --------- any code following this statement is unreachable
              |
              = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            4 |         
              |         ~

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "duplicate_local",
        "DupLocal.java",
        indoc! {"
            public class DupLocal {
                void m() {
                    int a = 1;
                    int a = 2;
                }
            }
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            DupLocal.java:4: error: variable a is already defined in this scope
                    int a = 2;
                        ^
            1 error
        "},
        indoc! {"
            error[J0101]: variable a is already defined in this scope
             --> DupLocal.java:4:13
              |
            4 |         int a = 2;
              |             ^
             ::: DupLocal.java:3:13
              |
            3 |         int a = 1;
              |             - previous definition of `a` here
              |
              = help: rename this variable or remove the duplicate declaration

            error: aborting due to 1 previous error
        "},
    );

    assert_both_reject_exact(
        "sealed_violation",
        "SealedBad.java",
        indoc! {"
            sealed class Base permits Good {}
            final class Good extends Base {}
            final class Intruder extends Base {}
        "},
        SourceVersion::Java25,
        None,
        indoc! {"
            SealedBad.java:3: error: class Intruder is not allowed to extend sealed class: Base
            final class Intruder extends Base {}
                        ^
            1 error
        "},
        indoc! {"
            error[J0204]: class Intruder is not allowed to extend sealed class: Base
             --> SealedBad.java:3:13
              |
            3 | final class Intruder extends Base {}
              |             ^^^^^^^^
             ::: SealedBad.java:1:14
              |
            1 | sealed class Base permits Good {}
              |              ---- sealed type `Base` declared here
              |
              = help: add `Intruder` to the `permits` clause of `Base`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn oracle_error_formats_classic_and_annotated_plain_and_colored() {
    let src = "public class Bad {\n    int x = \"hello\";\n}\n";
    let compile_with = |fmt: ErrorFormat, color: ColorMode| -> Option<String> {
        let compiler = make_compiler(SourceVersion::Java25, None, fmt, color)?;
        match compiler.compile_sources(&[SourceUnit::new("Bad.java", src)]) {
            Err(Error::CompilationFailed { rendered, .. }) => Some(rendered),
            other => panic!("expected CompilationFailed, got {other:?}"),
        }
    };

    let Some(classic_out) = compile_with(ErrorFormat::Classic, ColorMode::Never) else {
        return;
    };
    assert_eq!(
        classic_out,
        indoc! {r#"
            Bad.java:2: error: incompatible types: java.lang.String cannot be converted to int
                int x = "hello";
                        ^
            1 error
        "#}
    );

    let annotated_plain =
        compile_with(ErrorFormat::Annotated, ColorMode::Never).expect("annotated plain");
    assert_eq!(
        annotated_plain,
        indoc! {r#"
            error[J0210]: incompatible types: required `int`, provided `java.lang.String`
             --> Bad.java:2:13
              |
            2 |     int x = "hello";
              |             ^^^^^^^
              |
              = help: parse the string with `Integer.parseInt(...)`
            2 |     int x = Integer.parseInt("hello");
              |             +++++++++++++++++       +

            error: aborting due to 1 previous error
        "#}
    );

    let annotated_color =
        compile_with(ErrorFormat::Annotated, ColorMode::Always).expect("annotated color");
    assert_eq!(
        annotated_color,
        indoc! {"
            \x1b[1m\x1b[31merror[J0210]\x1b[0m\x1b[1m: incompatible types: required `int`, provided `java.lang.String`\x1b[0m
             \x1b[1m\x1b[34m-->\x1b[0m Bad.java:2:13
              \x1b[1m\x1b[34m|\x1b[0m
            \x1b[1m\x1b[34m2 |\x1b[0m     int x = \"hello\";
              \x1b[1m\x1b[34m|\x1b[0m             \x1b[1m\x1b[31m^^^^^^^\x1b[0m
              \x1b[1m\x1b[34m|\x1b[0m
              \x1b[1m\x1b[34m=\x1b[0m \x1b[1m\x1b[32mhelp\x1b[0m: parse the string with `Integer.parseInt(...)`
            \x1b[1m\x1b[34m2 |\x1b[0m     int x = Integer.parseInt(\"hello\");
              \x1b[1m\x1b[34m|\x1b[0m             \x1b[1m\x1b[32m+++++++++++++++++       +\x1b[0m

            \x1b[1m\x1b[31merror\x1b[0m\x1b[1m: aborting due to 1 previous error\x1b[0m
        "}
    );
}
