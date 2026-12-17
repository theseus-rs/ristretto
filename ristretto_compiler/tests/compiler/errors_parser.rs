//! Syntax and literal-decode error tests (`J0002` / `DiagnosticCode::SYNTAX`) with complete
//! exact multi-line verification of BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::{assert_error_exact, assert_error_version_exact};
use indoc::indoc;
use ristretto_compiler::SourceVersion;

#[test]
fn syntax_missing_semicolon_on_field() {
    assert_error_exact(
        "MissingSemi.java",
        indoc! {"
            public class MissingSemi {
                int x = 42
            }
        "},
        indoc! {"
            MissingSemi.java:2: error: ';' expected
                int x = 42
                          ^
            1 error
        "},
        indoc! {"
            error[J0002]: ';' expected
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
fn syntax_missing_closing_brace() {
    assert_error_exact(
        "MissingBrace.java",
        indoc! {"
            public class MissingBrace {
                int x = 1;
        "},
        indoc! {"
            MissingBrace.java:3: error: '}' expected

            ^
            1 error
        "},
        indoc! {"
            error[J0002]: '}' expected
             --> MissingBrace.java:3:1
              |
            3 | 
              | ^
             ::: MissingBrace.java:1:27
              |
            1 | public class MissingBrace {
              |                           - unclosed '{' opened here
              |
              = help: add the missing closing '}'

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_missing_closing_paren_in_if() {
    assert_error_exact(
        "MissingParen.java",
        indoc! {"
            public class MissingParen {
                void m(boolean b) {
                    if (b {
                    }
                }
            }
        "},
        indoc! {"
            MissingParen.java:3: error: ')' expected
                    if (b {
                          ^
            1 error
        "},
        indoc! {"
            error[J0002]: ')' expected
             --> MissingParen.java:3:15
              |
            3 |         if (b {
              |               ^
              |
              = help: add the missing closing ')'

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_missing_type_argument_closing_angle() {
    assert_error_exact(
        "MissingGt.java",
        indoc! {"
            import java.util.List;
            public class MissingGt {
                List<String xs;
            }
        "},
        indoc! {"
            MissingGt.java:3: error: '>' expected
                List<String xs;
                            ^
            1 error
        "},
        indoc! {"
            error[J0002]: '>' expected
             --> MissingGt.java:3:17
              |
            3 |     List<String xs;
              |                 ^^
              |
              = help: close the generic type list with `>`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_missing_identifier_in_class_decl() {
    assert_error_exact(
        "MissingIdent.java",
        indoc! {"
            public class {
            }
        "},
        indoc! {"
            MissingIdent.java:1: error: identifier expected
            public class {
                         ^
            1 error
        "},
        indoc! {"
            error[J0002]: identifier expected
             --> MissingIdent.java:1:14
              |
            1 | public class {
              |              ^
              |
              = help: provide a valid Java identifier

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_underscore_keyword_in_java17() {
    assert_error_version_exact(
        "UnderKw.java",
        indoc! {"
            public class UnderKw {
                void m() {
                    int _ = 1;
                }
            }
        "},
        SourceVersion::Java17,
        indoc! {"
            UnderKw.java:3: error: as of release 9, '_' is a keyword, and may not be used as an identifier
                    int _ = 1;
                        ^
            1 error
        "},
        indoc! {"
            error[J0002]: as of release 9, '_' is a keyword, and may not be used as an identifier
             --> UnderKw.java:3:13
              |
            3 |         int _ = 1;
              |             ^
              |
              = help: rename this identifier, or compile with `--release 22` or higher to use `_` for unnamed variables

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_repeated_modifiers() {
    assert_error_exact(
        "RepMod.java",
        indoc! {"
            public public class RepMod {
                static static int x = 1;
            }
        "},
        indoc! {"
            RepMod.java:1: error: repeated modifier 'public'
            public public class RepMod {
                   ^
            RepMod.java:2: error: repeated modifier 'static'
                static static int x = 1;
                       ^
            2 errors
        "},
        indoc! {"
            error[J0002]: repeated modifier 'public'
             --> RepMod.java:1:8
              |
            1 | public public class RepMod {
              |        ^^^^^^
              |
              = help: remove the duplicate `public` modifier

            error[J0002]: repeated modifier 'static'
             --> RepMod.java:2:12
              |
            2 |     static static int x = 1;
              |            ^^^^^^
              |
              = help: remove the duplicate `static` modifier

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_repeated_non_sealed_modifier() {
    assert_error_exact(
        "RepNonSealed.java",
        indoc! {"
            sealed class Base permits Sub {}
            non-sealed non-sealed class Sub extends Base {}
        "},
        indoc! {"
            RepNonSealed.java:2: error: repeated modifier 'non-sealed'
            non-sealed non-sealed class Sub extends Base {}
                       ^
            1 error
        "},
        indoc! {"
            error[J0002]: repeated modifier 'non-sealed'
             --> RepNonSealed.java:2:12
              |
            2 | non-sealed non-sealed class Sub extends Base {}
              |            ^^^^^^^^^^
              |
              = help: remove the duplicate `non-sealed` modifier

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_compact_source_file_cannot_declare_package() {
    assert_error_exact(
        "CompactPkg.java",
        indoc! {"
            package demo;
            void main() {
            }
        "},
        indoc! {"
            CompactPkg.java:2: error: compact source files cannot declare a package statement
            void main() {
            ^
            1 error
        "},
        indoc! {"
            error[J0002]: compact source files cannot declare a package statement
             --> CompactPkg.java:2:1
              |
            2 | void main() {
              | ^^^^
              |
              = help: remove the `package` declaration, or wrap the members in an explicit class declaration

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_try_without_catch_finally_or_resources() {
    assert_error_exact(
        "BareTry.java",
        indoc! {"
            public class BareTry {
                void m() {
                    try {
                    }
                }
            }
        "},
        indoc! {"
            BareTry.java:3: error: 'try' without 'catch', 'finally' or resource declarations
                    try {
                    ^
            1 error
        "},
        indoc! {"
            error[J0002]: 'try' without 'catch', 'finally' or resource declarations
             --> BareTry.java:3:9
              |
            3 |         try {
              |         ^^^
              |
              = help: add a `catch (...) { ... }` block, a `finally { ... }` block, or a resource declaration `try (...)`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_switch_case_or_default_expected() {
    assert_error_exact(
        "BadSwitch.java",
        indoc! {"
            public class BadSwitch {
                void m(int x) {
                    switch (x) {
                        1;
                    }
                }
            }
        "},
        indoc! {"
            BadSwitch.java:4: error: 'case' or 'default' expected
                        1;
                        ^
            BadSwitch.java:4: error: 'case' or 'default' expected
                        1;
                         ^
            2 errors
        "},
        indoc! {"
            error[J0002]: 'case' or 'default' expected
             --> BadSwitch.java:4:13
              |
            4 |             1;
              |             ^
              |
              = help: add a `case <value>:` / `case <value> ->` or `default` branch inside the `switch` body

            error[J0002]: 'case' or 'default' expected
             --> BadSwitch.java:4:14
              |
            4 |             1;
              |              ^
              |
              = help: add a `case <value>:` / `case <value> ->` or `default` branch inside the `switch` body

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_switch_mixed_case_kinds() {
    assert_error_exact(
        "MixSwitch.java",
        indoc! {"
            public class MixSwitch {
                void m(int x) {
                    switch (x) {
                        case 1:
                            break;
                        case 2 -> {}
                    }
                }
            }
        "},
        indoc! {"
            MixSwitch.java:6: error: different case kinds used in the switch
                        case 2 -> {}
                                  ^
            1 error
        "},
        indoc! {"
            error[J0002]: different case kinds used in the switch
             --> MixSwitch.java:6:23
              |
            6 |             case 2 -> {}
              |                       ^
              |
              = help: use either arrow rules (`case X -> ...`) or colon labels (`case X: ...`) consistently within the same `switch`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_empty_char_literal() {
    assert_error_exact(
        "EmptyChar.java",
        indoc! {"
            public class EmptyChar {
                char c = '';
            }
        "},
        indoc! {"
            EmptyChar.java:2: error: empty character literal
                char c = '';
                         ^
            1 error
        "},
        indoc! {r#"
            error[J0002]: empty character literal
             --> EmptyChar.java:2:14
              |
            2 |     char c = '';
              |              ^^
              |
              = help: character literals must contain exactly one character (use `""` for an empty string)

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn syntax_multi_char_literal() {
    assert_error_exact(
        "MultiChar.java",
        indoc! {"
            public class MultiChar {
                char c = 'ab';
            }
        "},
        indoc! {"
            MultiChar.java:2: error: unclosed character literal
                char c = 'ab';
                         ^
            1 error
        "},
        indoc! {r#"
            error[J0002]: unclosed character literal
             --> MultiChar.java:2:14
              |
            2 |     char c = 'ab';
              |              ^^^^
              |
              = help: character literals hold a single UTF-16 char; use double quotes `"..."` for a `String`

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn syntax_illegal_escape_in_char_string_and_text_block() {
    assert_error_exact(
        "BadEscapes.java",
        indoc! {r#"
            public class BadEscapes {
                char c = '\q';
                String s = "\z";
                String t = """
                    \k
                    """;
            }
        "#},
        indoc! {r#"
            BadEscapes.java:2: error: illegal escape character: '\q'
                char c = '\q';
                         ^
            BadEscapes.java:3: error: illegal escape character: '\z'
                String s = "\z";
                           ^
            BadEscapes.java:4: error: illegal escape character: '\k'
                String t = """
                           ^
            3 errors
        "#},
        indoc! {r#"
            error[J0002]: illegal escape character: '\q'
             --> BadEscapes.java:2:14
              |
            2 |     char c = '\q';
              |              ^^^^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error[J0002]: illegal escape character: '\z'
             --> BadEscapes.java:3:16
              |
            3 |     String s = "\z";
              |                ^^^^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error[J0002]: illegal escape character: '\k'
             --> BadEscapes.java:4:16
              |
            4 | /     String t = """
            5 | |         \k
            6 | |         """;
              | |___________^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn syntax_switch_mixed_case_kinds_arrow_then_colon() {
    assert_error_exact(
        "MixSwitchRev.java",
        indoc! {"
            public class MixSwitchRev {
                void m(int x) {
                    switch (x) {
                        case 1 -> {}
                        case 2:
                            break;
                    }
                }
            }
        "},
        indoc! {"
            MixSwitchRev.java:6: error: different case kinds used in the switch
                            break;
                            ^
            1 error
        "},
        indoc! {"
            error[J0002]: different case kinds used in the switch
             --> MixSwitchRev.java:6:17
              |
            6 |                 break;
              |                 ^^^^^
              |
              = help: use either arrow rules (`case X -> ...`) or colon labels (`case X: ...`) consistently within the same `switch`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_missing_brackets_parens_braces_and_expression() {
    assert_error_exact(
        "MissDelim.java",
        indoc! {"
            public class MissDelim {
                void m(int[] a) {
                    int x = ;
                    int y = a[0;
                }
            }
        "},
        indoc! {"
            MissDelim.java:3: error: expression expected
                    int x = ;
                            ^
            MissDelim.java:4: error: ']' expected
                    int y = a[0;
                               ^
            2 errors
        "},
        indoc! {"
            error[J0002]: expression expected
             --> MissDelim.java:3:17
              |
            3 |         int x = ;
              |                 ^
              |
              = help: provide a valid expression here

            error[J0002]: ']' expected
             --> MissDelim.java:4:20
              |
            4 |         int y = a[0;
              |                    ^
              |
              = help: add the missing closing ']'

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_escape_s_not_supported_in_java14() {
    assert_error_version_exact(
        "EscS14.java",
        indoc! {r#"
            public class EscS14 {
                String s = "a\sb";
            }
        "#},
        SourceVersion::Java14,
        indoc! {r#"
            EscS14.java:2: error: escape sequence '\s' is not supported in -source 14
                String s = "a\sb";
                           ^
            1 error
        "#},
        indoc! {r#"
            error[J0002]: escape sequence '\s' is not supported in -source 14
             --> EscS14.java:2:16
              |
            2 |     String s = "a\sb";
              |                ^^^^^^
              |
              = help: compile with `--release 15` or `-source 15` (or higher) to use `\s` escapes

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn syntax_module_missing_body_brace() {
    assert_error_exact(
        "module-info.java",
        indoc! {"
            module demo.mod
        "},
        indoc! {"
            module-info.java:2: error: '{' expected

            ^
            module-info.java:2: error: '}' expected

            ^
            2 errors
        "},
        indoc! {"
            error[J0002]: '{' expected
             --> module-info.java:2:1
              |
            2 | 
              | ^
              |
              = help: insert '{' here

            error[J0002]: '}' expected
             --> module-info.java:2:1
              |
            2 | 
              | ^
              |
              = help: add the missing closing '}'

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_module_provides_missing_with_and_unknown_directive() {
    assert_error_exact(
        "module-info.java",
        indoc! {"
            module demo.mod {
                provides a.Svc a.Impl;
                bogus;
            }
        "},
        indoc! {"
            module-info.java:2: error: 'with' expected
                provides a.Svc a.Impl;
                               ^
            module-info.java:3: error: module directive expected
                bogus;
                ^
            2 errors
        "},
        indoc! {"
            error[J0002]: 'with' expected
             --> module-info.java:2:20
              |
            2 |     provides a.Svc a.Impl;
              |                    ^
              |
              = help: specify at least one implementation class after `with`, e.g., `provides Service with Impl;`

            error[J0002]: module directive expected
             --> module-info.java:3:5
              |
            3 |     bogus;
              |     ^^^^^
              |
              = help: expected `requires`, `exports`, `opens`, `uses`, or `provides`

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_top_level_type_decl_expected() {
    assert_error_exact(
        "BadTop.java",
        indoc! {"
            public 123;
        "},
        indoc! {"
            BadTop.java:1: error: class, interface, enum, or record expected
            public 123;
                   ^
            1 error
        "},
        indoc! {"
            error[J0002]: class, interface, enum, or record expected
             --> BadTop.java:1:8
              |
            1 | public 123;
              |        ^^^
              |
              = help: declare a `class`, `interface`, `enum`, or `record`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_type_expected_in_class_and_enum_body() {
    assert_error_exact(
        "BadMembers.java",
        indoc! {"
            public class BadMembers {
                123;
            }
            enum BadEnum {
                A;
                456;
            }
        "},
        indoc! {"
            BadMembers.java:2: error: type expected
                123;
                ^
            BadMembers.java:6: error: type expected
                456;
                ^
            2 errors
        "},
        indoc! {"
            error[J0002]: type expected
             --> BadMembers.java:2:5
              |
            2 |     123;
              |     ^^^
              |
              = help: provide a primitive type, class/interface name, or array type

            error[J0002]: type expected
             --> BadMembers.java:6:5
              |
            6 |     456;
              |     ^^^
              |
              = help: provide a primitive type, class/interface name, or array type

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_stray_closing_paren_in_block() {
    assert_error_exact(
        "BadStmt.java",
        indoc! {"
            public class BadStmt {
                void m() {
                    )
                }
            }
        "},
        indoc! {"
            BadStmt.java:3: error: expression expected
                    )
                    ^
            1 error
        "},
        indoc! {"
            error[J0002]: expression expected
             --> BadStmt.java:3:9
              |
            3 |         )
              |         ^
              |
              = help: provide a valid expression here

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_type_expected_in_extends_clause() {
    assert_error_exact(
        "BadExtType.java",
        indoc! {"
            public class BadExtType extends 123 {}
        "},
        indoc! {"
            BadExtType.java:1: error: type expected
            public class BadExtType extends 123 {}
                                            ^
            1 error
        "},
        indoc! {"
            error[J0002]: type expected
             --> BadExtType.java:1:33
              |
            1 | public class BadExtType extends 123 {}
              |                                 ^^^
              |
              = help: provide a primitive type, class/interface name, or array type

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn syntax_do_while_missing_while_and_ternary_missing_colon() {
    assert_error_exact(
        "BadCtrl.java",
        indoc! {"
            public class BadCtrl {
                int m(boolean b) {
                    do {} ;
                    return b ? 1 ;
                }
            }
        "},
        indoc! {"
            BadCtrl.java:3: error: 'while' expected
                    do {} ;
                          ^
            BadCtrl.java:4: error: ':' expected
                    return b ? 1 ;
                                 ^
            2 errors
        "},
        indoc! {"
            error[J0002]: 'while' expected
             --> BadCtrl.java:3:15
              |
            3 |         do {} ;
              |               ^
              |
              = help: a `do { ... }` loop must end with `while (<condition>);`

            error[J0002]: ':' expected
             --> BadCtrl.java:4:22
              |
            4 |         return b ? 1 ;
              |                      ^
              |
              = help: add `:` after the `case`/`default` label or ternary `?` branch

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn syntax_repeated_member_modifiers_comprehensive() {
    assert_error_exact(
        "RepAllMods.java",
        indoc! {"
            public class RepAllMods {
                private private int a;
                final final int b = 1;
                volatile volatile int c;
                transient transient int d;
                synchronized synchronized void m() {}
            }
        "},
        indoc! {"
            RepAllMods.java:2: error: repeated modifier 'private'
                private private int a;
                        ^
            RepAllMods.java:3: error: repeated modifier 'final'
                final final int b = 1;
                      ^
            RepAllMods.java:4: error: repeated modifier 'volatile'
                volatile volatile int c;
                         ^
            RepAllMods.java:5: error: repeated modifier 'transient'
                transient transient int d;
                          ^
            RepAllMods.java:6: error: repeated modifier 'synchronized'
                synchronized synchronized void m() {}
                             ^
            5 errors
        "},
        indoc! {"
            error[J0002]: repeated modifier 'private'
             --> RepAllMods.java:2:13
              |
            2 |     private private int a;
              |             ^^^^^^^
              |
              = help: remove the duplicate `private` modifier

            error[J0002]: repeated modifier 'final'
             --> RepAllMods.java:3:11
              |
            3 |     final final int b = 1;
              |           ^^^^^
              |
              = help: remove the duplicate `final` modifier

            error[J0002]: repeated modifier 'volatile'
             --> RepAllMods.java:4:14
              |
            4 |     volatile volatile int c;
              |              ^^^^^^^^
              |
              = help: remove the duplicate `volatile` modifier

            error[J0002]: repeated modifier 'transient'
             --> RepAllMods.java:5:15
              |
            5 |     transient transient int d;
              |               ^^^^^^^^^
              |
              = help: remove the duplicate `transient` modifier

            error[J0002]: repeated modifier 'synchronized'
             --> RepAllMods.java:6:18
              |
            6 |     synchronized synchronized void m() {}
              |                  ^^^^^^^^^^^^
              |
              = help: remove the duplicate `synchronized` modifier

            error: aborting due to 5 previous errors
        "},
    );
}

#[test]
fn syntax_escape_s_in_char_on_java14() {
    assert_error_version_exact(
        "EscSChar14.java",
        indoc! {r"
            public class EscSChar14 {
                char c = '\s';
            }
        "},
        SourceVersion::Java14,
        indoc! {r"
            EscSChar14.java:2: error: escape sequence '\s' is not supported in -source 14
                char c = '\s';
                         ^
            1 error
        "},
        indoc! {r"
            error[J0002]: escape sequence '\s' is not supported in -source 14
             --> EscSChar14.java:2:14
              |
            2 |     char c = '\s';
              |              ^^^^
              |
              = help: compile with `--release 15` or `-source 15` (or higher) to use `\s` escapes

            error: aborting due to 1 previous error
        "},
    );
}
