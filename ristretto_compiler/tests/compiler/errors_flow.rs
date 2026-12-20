//! Control-flow, reachability, final-variable flow, exception/warning/general diagnostic codes,
//! and renderer edge-case tests (`J0300` `FLOW`, `J0301` `REACHABILITY`, `J0302` `EXCEPTION`,
//! `J0400` `WARNING`, `J0999` `GENERAL`) with complete exact multi-line verification of BOTH
//! `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::assert_error_exact;
use indoc::indoc;
use ristretto_compiler::{
    ColorMode, Diagnostic, DiagnosticBag, DiagnosticCode, ErrorFormat, FileId, Label, Severity,
    SourceFile, Span, render_diagnostics,
};

// ---------------------------------------------------------------------------
// J0300 — FLOW (final variable reassignment)
// ---------------------------------------------------------------------------

#[test]
fn flow_assign_to_final_local_and_parameter() {
    assert_error_exact(
        "FinalAssign.java",
        indoc! {"
            public class FinalAssign {
                void m(final int p) {
                    final int x = 1;
                    x = 2;
                    x += 3;
                    p = 9;
                }
            }
        "},
        indoc! {"
            FinalAssign.java:4: error: cannot assign a value to final variable x
                    x = 2;
                    ^
            FinalAssign.java:5: error: cannot assign a value to final variable x
                    x += 3;
                    ^
            FinalAssign.java:6: error: cannot assign a value to final variable p
                    p = 9;
                    ^
            3 errors
        "},
        indoc! {"
            error[J0300]: cannot assign a value to final variable x
             --> FinalAssign.java:4:9
              |
            4 |         x = 2;
              |         ^
             ::: FinalAssign.java:3:19
              |
            3 |         final int x = 1;
              |                   - declared `final` here
              |
              = help: remove `final` from `x` if it needs to be reassigned

            error[J0300]: cannot assign a value to final variable x
             --> FinalAssign.java:5:9
              |
            5 |         x += 3;
              |         ^
             ::: FinalAssign.java:3:19
              |
            3 |         final int x = 1;
              |                   - declared `final` here
              |
              = help: remove `final` from `x` if it needs to be reassigned

            error[J0300]: cannot assign a value to final variable p
             --> FinalAssign.java:6:9
              |
            6 |         p = 9;
              |         ^
             ::: FinalAssign.java:2:22
              |
            2 |     void m(final int p) {
              |                      - declared `final` here
              |
              = help: remove `final` from `p` if it needs to be reassigned

            error: aborting due to 3 previous errors
        "},
    );
}

// ---------------------------------------------------------------------------
// J0301 — REACHABILITY (missing return & unreachable statements)
// ---------------------------------------------------------------------------

#[test]
fn reachability_missing_return_across_control_flow() {
    assert_error_exact(
        "MissingRet.java",
        indoc! {"
            public class MissingRet {
                int empty() {
                }
                int ifOnly(boolean b) {
                    if (b) return 1;
                }
                int switchNoDefault(int x) {
                    switch (x) {
                        case 1: return 1;
                    }
                }
                int tryCatchFallsThrough(boolean b) {
                    try {
                        return 1;
                    } catch (RuntimeException e) {
                    }
                }
            }
        "},
        indoc! {"
            MissingRet.java:3: error: missing return statement
                }
                ^
            MissingRet.java:6: error: missing return statement
                }
                ^
            MissingRet.java:11: error: missing return statement
                }
                ^
            MissingRet.java:17: error: missing return statement
                }
                ^
            4 errors
        "},
        indoc! {"
            error[J0320]: missing return statement
             --> MissingRet.java:3:5
              |
            3 |     }
              |     ^
             ::: MissingRet.java:2:5
              |
            2 |     int empty() {
              |     --- expected return value of type `int` because of this return type
              |
              = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error[J0320]: missing return statement
             --> MissingRet.java:6:5
              |
            6 |     }
              |     ^
             ::: MissingRet.java:4:5
              |
            4 |     int ifOnly(boolean b) {
              |     --- expected return value of type `int` because of this return type
              |
              = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error[J0320]: missing return statement
              --> MissingRet.java:11:5
               |
            11 |     }
               |     ^
              ::: MissingRet.java:7:5
               |
             7 |     int switchNoDefault(int x) {
               |     --- expected return value of type `int` because of this return type
               |
               = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error[J0320]: missing return statement
              --> MissingRet.java:17:5
               |
            17 |     }
               |     ^
              ::: MissingRet.java:12:5
               |
            12 |     int tryCatchFallsThrough(boolean b) {
               |     --- expected return value of type `int` because of this return type
               |
               = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn reachability_unreachable_after_return_throw_loops_and_false_guards() {
    assert_error_exact(
        "Unreach.java",
        indoc! {"
            public class Unreach {
                int afterReturn() {
                    return 1;
                    int a = 2;
                }
                void afterThrow() {
                    throw new RuntimeException();
                    int b = 3;
                }
                void afterInfiniteWhile() {
                    while (true) {}
                    int c = 4;
                }
                void afterInfiniteFor() {
                    for (;;) {}
                    int d = 5;
                }
                void falseWhileAndFor() {
                    while (false) {
                        int e = 6;
                    }
                    for (; false; ) {
                        int f = 7;
                    }
                }
            }
        "},
        indoc! {"
            Unreach.java:4: error: unreachable statement
                    int a = 2;
                    ^
            Unreach.java:8: error: unreachable statement
                    int b = 3;
                    ^
            Unreach.java:12: error: unreachable statement
                    int c = 4;
                    ^
            Unreach.java:16: error: unreachable statement
                    int d = 5;
                    ^
            Unreach.java:19: error: unreachable statement
                    while (false) {
                                  ^
            Unreach.java:22: error: unreachable statement
                    for (; false; ) {
                                    ^
            6 errors
        "},
        indoc! {"
            error[J0321]: unreachable statement
             --> Unreach.java:4:9
              |
            4 |         int a = 2;
              |         ^^^^^^^^^^
             ::: Unreach.java:3:9
              |
            3 |         return 1;
              |         --------- any code following this statement is unreachable
              |
              = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            4 |         
              |         ~

            error[J0321]: unreachable statement
             --> Unreach.java:8:9
              |
            8 |         int b = 3;
              |         ^^^^^^^^^^
             ::: Unreach.java:7:9
              |
            7 |         throw new RuntimeException();
              |         ----------------------------- any code following this statement is unreachable
              |
              = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            8 |         
              |         ~

            error[J0321]: unreachable statement
              --> Unreach.java:12:9
               |
            12 |         int c = 4;
               |         ^^^^^^^^^^
              ::: Unreach.java:11:9
               |
            11 |         while (true) {}
               |         --------------- any code following this statement is unreachable
               |
               = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            12 |         
               |         ~

            error[J0321]: unreachable statement
              --> Unreach.java:16:9
               |
            16 |         int d = 5;
               |         ^^^^^^^^^^
              ::: Unreach.java:15:9
               |
            15 |         for (;;) {}
               |         ----------- any code following this statement is unreachable
               |
               = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            16 |         
               |         ~

            error[J0301]: unreachable statement
              --> Unreach.java:19:23
               |
            19 | /         while (false) {
            20 | |             int e = 6;
            21 | |         }
               | |_________^
              ::: Unreach.java:19:16
               |
            19 |         while (false) {
               |                ----- condition is always `false`
               |
               = help: the loop condition is a compile-time `false` constant, so the body can never execute

            error[J0301]: unreachable statement
              --> Unreach.java:22:25
               |
            22 | /         for (; false; ) {
            23 | |             int f = 7;
            24 | |         }
               | |_________^
              ::: Unreach.java:22:16
               |
            22 |         for (; false; ) {
               |                ----- condition is always `false`
               |
               = help: the `for` loop condition is a compile-time `false` constant, so the body can never execute

            error: aborting due to 6 previous errors
        "},
    );
}

#[test]
fn reachability_unreachable_after_if_else_both_returning_and_break() {
    assert_error_exact(
        "UnreachBranch.java",
        indoc! {"
            public class UnreachBranch {
                int f(boolean b) {
                    if (b) {
                        return 1;
                    } else {
                        return 2;
                    }
                    return 3;
                }
                void g() {
                    while (true) {
                        break;
                        int dead = 0;
                    }
                }
            }
        "},
        indoc! {"
            UnreachBranch.java:8: error: unreachable statement
                    return 3;
                    ^
            UnreachBranch.java:13: error: unreachable statement
                        int dead = 0;
                        ^
            2 errors
        "},
        indoc! {"
            error[J0321]: unreachable statement
             --> UnreachBranch.java:8:9
              |
            8 |         return 3;
              |         ^^^^^^^^^
             ::: UnreachBranch.java:3:9
              |
            3 | /         if (b) {
            ...
            7 | |         }
              | |_________- any code following this statement is unreachable
              |
              = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            8 |         
              |         ~

            error[J0321]: unreachable statement
              --> UnreachBranch.java:13:13
               |
            13 |             int dead = 0;
               |             ^^^^^^^^^^^^^
              ::: UnreachBranch.java:12:13
               |
            12 |             break;
               |             ------ any code following this statement is unreachable
               |
               = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            13 |             
               |             ~

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn reachability_unreachable_after_continue_and_try_finally() {
    assert_error_exact(
        "UnreachLoopTry.java",
        indoc! {"
            public class UnreachLoopTry {
                void loopCont() {
                    for (int i = 0; i < 10; i++) {
                        continue;
                        int dead = 1;
                    }
                }
                int tryFinallyDead() {
                    try {
                        return 1;
                    } finally {
                        return 2;
                    }
                    return 3;
                }
            }
        "},
        indoc! {"
            UnreachLoopTry.java:5: error: unreachable statement
                        int dead = 1;
                        ^
            UnreachLoopTry.java:14: error: unreachable statement
                    return 3;
                    ^
            2 errors
        "},
        indoc! {"
            error[J0321]: unreachable statement
             --> UnreachLoopTry.java:5:13
              |
            5 |             int dead = 1;
              |             ^^^^^^^^^^^^^
             ::: UnreachLoopTry.java:4:13
              |
            4 |             continue;
              |             --------- any code following this statement is unreachable
              |
              = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            5 |             
              |             ~

            error[J0321]: unreachable statement
              --> UnreachLoopTry.java:14:9
               |
            14 |         return 3;
               |         ^^^^^^^^^
              ::: UnreachLoopTry.java:9:9
               |
             9 | /         try {
            ...
            13 | |         }
               | |_________- any code following this statement is unreachable
               |
               = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            14 |         
               |         ~

            error: aborting due to 2 previous errors
        "},
    );
}

// ---------------------------------------------------------------------------
// J0302 (EXCEPTION), J0400 (WARNING), J0999 (GENERAL), and Formatter Edge Cases
// ---------------------------------------------------------------------------

#[test]
fn diagnostic_renderer_exception_warning_general_labels_notes_help_and_tabs() {
    let src = "public class Demo {\n\tvoid f() {\n\t\tthrow new java.io.IOException();\n\t}\n}\n";
    let file = SourceFile::new(FileId(0), "Demo.java", src);
    let method_off = u32::try_from(src.find("void f()").expect("find f")).expect("u32");
    let throw_off = u32::try_from(src.find("throw new").expect("find throw")).expect("u32");
    let throw_end =
        throw_off + u32::try_from("throw new java.io.IOException();".len()).expect("u32");

    let exc_diag = Diagnostic::error(
        DiagnosticCode::EXCEPTION,
        Span::offsets(FileId(0), throw_off, throw_end),
        "unreported exception java.io.IOException; must be caught or declared to be thrown",
    )
    .with_label(Label::primary(
        Span::offsets(FileId(0), throw_off, throw_end),
        "checked exception thrown here",
    ))
    .with_label(Label::secondary(
        Span::offsets(FileId(0), method_off, method_off + 8),
        "enclosing method does not declare `throws IOException`",
    ))
    .with_note("java.io.IOException is a checked exception")
    .with_help("add `throws java.io.IOException` to `f()` or wrap in try/catch");

    let warn_diag = Diagnostic::warning(
        Some("deprecation"),
        Span::offsets(FileId(0), method_off, method_off + 8),
        "deprecated API usage",
    );

    let general_diag = Diagnostic::error(
        DiagnosticCode::GENERAL,
        Span::SYNTHETIC,
        "global compilation failure",
    );

    let mut note_diag = Diagnostic::error(
        DiagnosticCode::GENERAL,
        Span::SYNTHETIC,
        "recompile with -Xlint:deprecation for details",
    );
    note_diag.severity = Severity::Note;

    let diags = vec![exc_diag, warn_diag, general_diag, note_diag];

    let classic_out = render_diagnostics(
        &diags,
        std::slice::from_ref(&file),
        ErrorFormat::Classic,
        ColorMode::Never,
    );
    assert_eq!(
        classic_out,
        indoc! {"
            Demo.java:3: error: unreported exception java.io.IOException; must be caught or declared to be thrown
            \t\tthrow new java.io.IOException();
            \t\t^
            Demo.java:2: warning: [deprecation] deprecated API usage
            \tvoid f() {
            \t^
            error: global compilation failure
            note: recompile with -Xlint:deprecation for details
            2 errors
            1 warning
        "}
    );

    let annotated_out = render_diagnostics(
        &diags,
        std::slice::from_ref(&file),
        ErrorFormat::Annotated,
        ColorMode::Never,
    );
    assert_eq!(
        annotated_out,
        indoc! {"
            error[J0302]: unreported exception java.io.IOException; must be caught or declared to be thrown
             --> Demo.java:3:3
              |
            3 |         throw new java.io.IOException();
              |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ checked exception thrown here
             ::: Demo.java:2:2
              |
            2 |     void f() {
              |     -------- enclosing method does not declare `throws IOException`
              |
              = note: java.io.IOException is a checked exception
              = help: add `throws java.io.IOException` to `f()` or wrap in try/catch

            warning[J0400]: deprecated API usage
             --> Demo.java:2:2
              |
            2 |     void f() {
              |     ^^^^^^^^
              |

            error[J0999]: global compilation failure

            note[J0999]: recompile with -Xlint:deprecation for details

            error: aborting due to 2 previous errors
        "}
    );
}

#[test]
fn diagnostic_bag_werror_nowarn_warnings_only_and_multi_digit_gutter() {
    // Construct a 105-line file so line 102 exercises 3-digit gutter padding (`102 |`).
    let mut src = String::new();
    for _ in 0..101 {
        src.push_str("// filler\n");
    }
    let line102_start = u32::try_from(src.len()).expect("u32");
    src.push_str("    int deprecatedUse = 1;\n");
    let file = SourceFile::new(FileId(0), "Long.java", src);

    let span = Span::offsets(FileId(0), line102_start + 8, line102_start + 21);
    let mut bag = DiagnosticBag::new();
    bag.push(Diagnostic::warning(
        Some("unchecked"),
        span,
        "unchecked conversion",
    ));
    bag.push(Diagnostic::warning(
        None,
        Span::offsets(FileId(0), line102_start + 24, line102_start + 25),
        "redundant literal",
    ));

    // 1. Warnings-only rendering (both classic and annotated pluralize `2 warnings`).
    let classic_warn = render_diagnostics(
        bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Classic,
        ColorMode::Never,
    );
    assert_eq!(
        classic_warn,
        indoc! {"
            Long.java:102: warning: [unchecked] unchecked conversion
                int deprecatedUse = 1;
                    ^
            Long.java:102: warning: redundant literal
                int deprecatedUse = 1;
                                    ^
            2 warnings
        "}
    );

    let annotated_warn = render_diagnostics(
        bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Annotated,
        ColorMode::Never,
    );
    assert_eq!(
        annotated_warn,
        indoc! {"
            warning[J0400]: unchecked conversion
               --> Long.java:102:9
                |
            102 |     int deprecatedUse = 1;
                |         ^^^^^^^^^^^^^
                |

            warning[J0400]: redundant literal
               --> Long.java:102:25
                |
            102 |     int deprecatedUse = 1;
                |                         ^
                |

            warning: 2 warnings emitted
        "}
    );

    // 2. `-Werror` promotes warnings to errors.
    let mut werror_bag = bag.clone();
    werror_bag.promote_warnings_to_errors();
    assert_eq!(werror_bag.error_count(), 2);
    assert_eq!(werror_bag.warning_count(), 0);
    let classic_werror = render_diagnostics(
        werror_bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Classic,
        ColorMode::Never,
    );
    assert_eq!(
        classic_werror,
        indoc! {"
            Long.java:102: error: [unchecked] unchecked conversion
                int deprecatedUse = 1;
                    ^
            Long.java:102: error: redundant literal
                int deprecatedUse = 1;
                                    ^
            2 errors
        "}
    );
    let annotated_werror = render_diagnostics(
        werror_bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Annotated,
        ColorMode::Never,
    );
    assert_eq!(
        annotated_werror,
        indoc! {"
            error[J0400]: unchecked conversion
               --> Long.java:102:9
                |
            102 |     int deprecatedUse = 1;
                |         ^^^^^^^^^^^^^
                |

            error[J0400]: redundant literal
               --> Long.java:102:25
                |
            102 |     int deprecatedUse = 1;
                |                         ^
                |

            error: aborting due to 2 previous errors
        "}
    );

    // 3. `-nowarn` removes all warnings.
    let mut nowarn_bag = bag;
    nowarn_bag.suppress_warnings();
    assert_eq!(nowarn_bag.items(), []);
    assert_eq!(
        render_diagnostics(
            nowarn_bag.items(),
            std::slice::from_ref(&file),
            ErrorFormat::Classic,
            ColorMode::Never,
        ),
        ""
    );
    assert_eq!(
        render_diagnostics(
            nowarn_bag.items(),
            &[file],
            ErrorFormat::Annotated,
            ColorMode::Never,
        ),
        ""
    );
}

#[test]
fn diagnostic_annotated_ansi_color_exact_output() {
    let src = "public class Color {\n    int x = \"bad\";\n}\n";
    let file = SourceFile::new(FileId(0), "Color.java", src);
    let start = u32::try_from(src.find("\"bad\"").expect("find")).expect("u32");
    let diag = Diagnostic::error(
        DiagnosticCode::TYPE_MISMATCH,
        Span::offsets(FileId(0), start, start + 5),
        "incompatible types: java.lang.String cannot be converted to int",
    );

    let colored = render_diagnostics(&[diag], &[file], ErrorFormat::Annotated, ColorMode::Always);
    assert_eq!(
        colored,
        indoc! {"
            \x1b[1m\x1b[31merror[J0200]\x1b[0m\x1b[1m: incompatible types: java.lang.String cannot be converted to int\x1b[0m
             \x1b[1m\x1b[34m-->\x1b[0m Color.java:2:13
              \x1b[1m\x1b[34m|\x1b[0m
            \x1b[1m\x1b[34m2 |\x1b[0m     int x = \"bad\";
              \x1b[1m\x1b[34m|\x1b[0m             \x1b[1m\x1b[31m^^^^^\x1b[0m
              \x1b[1m\x1b[34m|\x1b[0m

            \x1b[1m\x1b[31merror\x1b[0m\x1b[1m: aborting due to 1 previous error\x1b[0m
        "}
    );
}

#[test]
fn flow_assign_to_final_catch_foreach_and_blank_final_local() {
    assert_error_exact(
        "FinalMore.java",
        indoc! {"
            public class FinalMore {
                void m(int[] xs) {
                    for (final int x : xs) {
                        x = 1;
                    }
                    try {
                    } catch (final RuntimeException e) {
                        e = null;
                    }
                }
            }
        "},
        indoc! {"
            FinalMore.java:4: error: cannot assign a value to final variable x
                        x = 1;
                        ^
            FinalMore.java:8: error: cannot assign a value to final variable e
                        e = null;
                        ^
            2 errors
        "},
        indoc! {"
            error[J0300]: cannot assign a value to final variable x
             --> FinalMore.java:4:13
              |
            4 |             x = 1;
              |             ^
             ::: FinalMore.java:3:24
              |
            3 |         for (final int x : xs) {
              |                        - declared `final` here
              |
              = help: remove `final` from `x` if it needs to be reassigned

            error[J0300]: cannot assign a value to final variable e
             --> FinalMore.java:8:13
              |
            8 |             e = null;
              |             ^
             ::: FinalMore.java:7:41
              |
            7 |         } catch (final RuntimeException e) {
              |                                         - declared `final` here
              |
              = help: remove `final` from `e` if it needs to be reassigned

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn reachability_missing_return_in_loops_and_else_if_and_try_finally() {
    assert_error_exact(
        "MissingRetMore.java",
        indoc! {"
            public class MissingRetMore {
                int whileCond(boolean b) {
                    while (b) {
                        return 1;
                    }
                }
                int forLoop(int n) {
                    for (int i = 0; i < n; i++) {
                        return i;
                    }
                }
                int elseIfNoElse(boolean a, boolean b) {
                    if (a) return 1;
                    else if (b) return 2;
                }
                int tryFinallyEmpty() {
                    try {
                    } finally {
                    }
                }
            }
        "},
        indoc! {"
            MissingRetMore.java:6: error: missing return statement
                }
                ^
            MissingRetMore.java:11: error: missing return statement
                }
                ^
            MissingRetMore.java:15: error: missing return statement
                }
                ^
            MissingRetMore.java:20: error: missing return statement
                }
                ^
            4 errors
        "},
        indoc! {"
            error[J0320]: missing return statement
             --> MissingRetMore.java:6:5
              |
            6 |     }
              |     ^
             ::: MissingRetMore.java:2:5
              |
            2 |     int whileCond(boolean b) {
              |     --- expected return value of type `int` because of this return type
              |
              = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error[J0320]: missing return statement
              --> MissingRetMore.java:11:5
               |
            11 |     }
               |     ^
              ::: MissingRetMore.java:7:5
               |
             7 |     int forLoop(int n) {
               |     --- expected return value of type `int` because of this return type
               |
               = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error[J0320]: missing return statement
              --> MissingRetMore.java:15:5
               |
            15 |     }
               |     ^
              ::: MissingRetMore.java:12:5
               |
            12 |     int elseIfNoElse(boolean a, boolean b) {
               |     --- expected return value of type `int` because of this return type
               |
               = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error[J0320]: missing return statement
              --> MissingRetMore.java:20:5
               |
            20 |     }
               |     ^
              ::: MissingRetMore.java:16:5
               |
            16 |     int tryFinallyEmpty() {
               |     --- expected return value of type `int` because of this return type
               |
               = help: ensure every control-flow path returns a value of type `int` or throws an exception

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn reachability_unreachable_after_try_catch_all_returning_and_for_false() {
    assert_error_exact(
        "UnreachMore.java",
        indoc! {"
            public class UnreachMore {
                int afterTryCatch() {
                    try {
                        return 1;
                    } catch (RuntimeException e) {
                        return 2;
                    }
                    int dead = 3;
                }
                void forFalse() {
                    for (; false; ) {
                        int never = 1;
                    }
                }
            }
        "},
        indoc! {"
            UnreachMore.java:8: error: unreachable statement
                    int dead = 3;
                    ^
            UnreachMore.java:11: error: unreachable statement
                    for (; false; ) {
                                    ^
            2 errors
        "},
        indoc! {"
            error[J0321]: unreachable statement
             --> UnreachMore.java:8:9
              |
            8 |         int dead = 3;
              |         ^^^^^^^^^^^^^
             ::: UnreachMore.java:3:9
              |
            3 | /         try {
            ...
            7 | |         }
              | |_________- any code following this statement is unreachable
              |
              = help: remove the unreachable code or check the preceding `return`, `throw`, `break`, `continue`, or infinite loop
            8 |         
              |         ~

            error[J0301]: unreachable statement
              --> UnreachMore.java:11:25
               |
            11 | /         for (; false; ) {
            12 | |             int never = 1;
            13 | |         }
               | |_________^
              ::: UnreachMore.java:11:16
               |
            11 |         for (; false; ) {
               |                ----- condition is always `false`
               |
               = help: the `for` loop condition is a compile-time `false` constant, so the body can never execute

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn diagnostic_renderer_synthetic_span_and_combined_error_warning_summary() {
    let src = indoc! {"
        public class MixDiag {
            int x = 1;
        }
    "};
    let file = SourceFile::new(FileId(0), "MixDiag.java", src);
    let x_pos = u32::try_from(src.find("x = 1").expect("find")).expect("u32");

    let mut bag = DiagnosticBag::new();
    bag.push(
        Diagnostic::error(
            DiagnosticCode::GENERAL,
            Span::SYNTHETIC,
            "synthetic failure",
        )
        .with_note("originated outside source files"),
    );
    bag.push(Diagnostic::warning(
        None,
        Span::offsets(FileId(0), x_pos, x_pos + 1),
        "unused field x",
    ));

    let classic = render_diagnostics(
        bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Classic,
        ColorMode::Never,
    );
    let annotated = render_diagnostics(
        bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Annotated,
        ColorMode::Never,
    );

    assert_eq!(
        classic,
        indoc! {"
            error: synthetic failure
            MixDiag.java:2: warning: unused field x
                int x = 1;
                    ^
            1 error
            1 warning
        "}
    );
    assert_eq!(
        annotated,
        indoc! {"
            error[J0999]: synthetic failure
              = note: originated outside source files

            warning[J0400]: unused field x
             --> MixDiag.java:2:9
              |
            2 |     int x = 1;
              |         ^
              |

            error: aborting due to 1 previous error
        "}
    );
}

#[test]
fn diagnostic_renderer_single_warning_and_sort_dedup() {
    let src = indoc! {"
        public class Dedup {
            int a = 1;
            int b = 2;
        }
    "};
    let file = SourceFile::new(FileId(0), "Dedup.java", src);
    let a_pos = u32::try_from(src.find("a = 1").expect("find")).expect("u32");
    let b_pos = u32::try_from(src.find("b = 2").expect("find")).expect("u32");

    let mut bag = DiagnosticBag::new();
    bag.push(Diagnostic::warning(
        None,
        Span::offsets(FileId(0), b_pos, b_pos + 1),
        "second warning",
    ));
    bag.push(Diagnostic::warning(
        None,
        Span::offsets(FileId(0), a_pos, a_pos + 1),
        "first warning",
    ));
    // Exact duplicate must be deduplicated by `sort_and_dedup`.
    bag.push(Diagnostic::warning(
        None,
        Span::offsets(FileId(0), a_pos, a_pos + 1),
        "first warning",
    ));
    bag.sort_and_dedup();

    assert_eq!(bag.warning_count(), 2);
    assert_eq!(bag.error_count(), 0);

    let classic = render_diagnostics(
        bag.items(),
        std::slice::from_ref(&file),
        ErrorFormat::Classic,
        ColorMode::Never,
    );
    let annotated = render_diagnostics(
        bag.items(),
        &[file],
        ErrorFormat::Annotated,
        ColorMode::Never,
    );

    assert_eq!(
        classic,
        indoc! {"
            Dedup.java:2: warning: first warning
                int a = 1;
                    ^
            Dedup.java:3: warning: second warning
                int b = 2;
                    ^
            2 warnings
        "}
    );
    assert_eq!(
        annotated,
        indoc! {"
            warning[J0400]: first warning
             --> Dedup.java:2:9
              |
            2 |     int a = 1;
              |         ^
              |

            warning[J0400]: second warning
             --> Dedup.java:3:9
              |
            3 |     int b = 2;
              |         ^
              |

            warning: 2 warnings emitted
        "}
    );
}

#[test]
fn guidance_secondary_labels_uninitialized_blank_final_and_lambda_capture() {
    assert_error_exact(
        "FlowHints.java",
        indoc! {"
            public class FlowHints {
                void m() {
                    int uninit;
                    int read = uninit;
                    final int once;
                    once = 1;
                    once = 2;
                    int mut = 0;
                    Runnable r = () -> System.out.println(mut);
                    mut = 1;
                }
            }
        "},
        indoc! {"
            FlowHints.java:4: error: variable uninit might not have been initialized
                    int read = uninit;
                               ^
            FlowHints.java:7: error: variable once might already have been assigned
                    once = 2;
                    ^
            FlowHints.java:9: error: local variables referenced from a lambda expression must be final or effectively final
                    Runnable r = () -> System.out.println(mut);
                                                          ^
            3 errors
        "},
        indoc! {"
            error[J0300]: variable uninit might not have been initialized
             --> FlowHints.java:4:20
              |
            4 |         int read = uninit;
              |                    ^^^^^^
             ::: FlowHints.java:3:13
              |
            3 |         int uninit;
              |             ------ declared here without an initializer
              |
              = help: initialize `uninit` before reading it (for example, give it a default value at its declaration or assign it on every branch)

            error[J0300]: variable once might already have been assigned
             --> FlowHints.java:7:9
              |
            7 |         once = 2;
              |         ^^^^
             ::: FlowHints.java:5:19
              |
            5 |         final int once;
              |                   ---- declared `final` here
             ::: FlowHints.java:6:9
              |
            6 |         once = 1;
              |         ---- first assigned here
              |
              = help: remove `final` from `once` if it needs multiple assignments, or ensure it is assigned at most once

            error[J0312]: variable `mut` used in lambda/inner class must be final or effectively final
              --> FlowHints.java:9:47
               |
             9 |         Runnable r = () -> System.out.println(mut);
               |                                               ^^^
              ::: FlowHints.java:8:13
               |
             8 |         int mut = 0;
               |             --- variable declared here
              ::: FlowHints.java:10:9
               |
            10 |         mut = 1;
               |         --- variable `mut` is mutated here
               |
               = help: avoid reassigning `mut` after initialization, or copy it into a separate `final` variable before capturing it

            error: aborting due to 3 previous errors
        "},
    );
}
