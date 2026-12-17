//! Lexical error tests (`J0001` / `DiagnosticCode::LEX`) with complete exact multi-line
//! verification of BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::{assert_error_exact, assert_error_version_exact};
use indoc::indoc;
use ristretto_compiler::SourceVersion;

#[test]
fn lex_illegal_unicode_escape_invalid_hex_digit() {
    assert_error_exact(
        "BadUnicode.java",
        indoc! {r"
            public class BadUnicode {
                int x = \u123g;
            }
        "},
        indoc! {r"
            BadUnicode.java:2: error: illegal character: '\'
                int x = \u123g;
                        ^
            BadUnicode.java:2: error: illegal unicode escape
                int x = \u123g;
                        ^
            BadUnicode.java:2: error: cannot find symbol
                int x = \u123g;
                         ^
              symbol:   class u123g
            BadUnicode.java:2: error: identifier expected
                int x = \u123g;
                              ^
            4 errors
        "},
        indoc! {r"
            error[J0001]: illegal character: '\'
             --> BadUnicode.java:2:13
              |
            2 |     int x = \u123g;
              |             ^
              |
              = help: remove or replace the unexpected character

            error[J0001]: illegal unicode escape
             --> BadUnicode.java:2:13
              |
            2 |     int x = \u123g;
              |             ^^^^^^
              |
              = help: Unicode escapes must have exactly four hexadecimal digits: `\uXXXX`

            error[J0100]: cannot find symbol
             --> BadUnicode.java:2:14
              |
            2 |     int x = \u123g;
              |              ^^^^^
              |
              = note: symbol:   class u123g
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error[J0002]: identifier expected
             --> BadUnicode.java:2:19
              |
            2 |     int x = \u123g;
              |                   ^
              |
              = help: provide a valid Java identifier

            error: aborting due to 4 previous errors
        "},
    );
}

#[test]
fn lex_illegal_unicode_escape_truncated() {
    assert_error_exact(
        "ShortUnicode.java",
        indoc! {r#"
            public class ShortUnicode {
                String s = "\u12";
            }
        "#},
        indoc! {r#"
            ShortUnicode.java:2: error: illegal escape character: '\u'
                String s = "\u12";
                           ^
            ShortUnicode.java:2: error: illegal unicode escape
                String s = "\u12";
                            ^
            2 errors
        "#},
        indoc! {r#"
            error[J0002]: illegal escape character: '\u'
             --> ShortUnicode.java:2:16
              |
            2 |     String s = "\u12";
              |                ^^^^^^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error[J0001]: illegal unicode escape
             --> ShortUnicode.java:2:17
              |
            2 |     String s = "\u12";
              |                 ^^^^^^
              |
              = help: Unicode escapes must have exactly four hexadecimal digits: `\uXXXX`

            error: aborting due to 2 previous errors
        "#},
    );
}

#[test]
fn lex_illegal_ascii_character() {
    assert_error_exact(
        "BadChar.java",
        indoc! {"
            public class BadChar {
                int x = 1; `
            }
        "},
        indoc! {"
            BadChar.java:2: error: illegal character: '`'
                int x = 1; `
                           ^
            1 error
        "},
        indoc! {"
            error[J0001]: illegal character: '`'
             --> BadChar.java:2:16
              |
            2 |     int x = 1; `
              |                ^
              |
              = help: remove or replace the unexpected character

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn lex_illegal_non_ascii_character() {
    assert_error_exact(
        "BadNonAscii.java",
        indoc! {"
            public class BadNonAscii {
                int x = 1; §
            }
        "},
        indoc! {"
            BadNonAscii.java:2: error: illegal character: '§'
                int x = 1; §
                           ^
            1 error
        "},
        indoc! {"
            error[J0001]: illegal character: '§'
             --> BadNonAscii.java:2:16
              |
            2 |     int x = 1; §
              |                ^
              |
              = help: remove or replace the unexpected character

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn lex_unclosed_block_comment() {
    assert_error_exact(
        "UnclosedComment.java",
        indoc! {"
            public class UnclosedComment {
                /* never closed
            }
        "},
        indoc! {"
            UnclosedComment.java:2: error: unclosed comment
                /* never closed
                ^
            UnclosedComment.java:4: error: '}' expected

            ^
            2 errors
        "},
        indoc! {"
            error[J0001]: unclosed comment
             --> UnclosedComment.java:2:5
              |
            2 | /     /* never closed
            3 | | }
              | |_^
              |
              = help: close the block comment with `*/`

            error[J0002]: '}' expected
             --> UnclosedComment.java:4:1
              |
            4 | 
              | ^
             ::: UnclosedComment.java:1:30
              |
            1 | public class UnclosedComment {
              |                              - unclosed '{' opened here
              |
              = help: add the missing closing '}'

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_unclosed_doc_comment() {
    assert_error_exact(
        "UnclosedDoc.java",
        "/** unclosed javadoc",
        indoc! {"
            UnclosedDoc.java:1: error: unclosed comment
            /** unclosed javadoc
            ^
            1 error
        "},
        indoc! {"
            error[J0001]: unclosed comment
             --> UnclosedDoc.java:1:1
              |
            1 | /** unclosed javadoc
              | ^^^^^^^^^^^^^^^^^^^^
              |
              = help: close the block comment with `*/`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn lex_malformed_decimal_float_missing_exponent() {
    assert_error_exact(
        "BadExp.java",
        indoc! {"
            public class BadExp {
                double d = 1.5e+;
            }
        "},
        indoc! {"
            BadExp.java:2: error: malformed floating-point literal
                double d = 1.5e+;
                           ^
            BadExp.java:2: error: malformed floating-point literal: 1.5e+
                double d = 1.5e+;
                           ^
            2 errors
        "},
        indoc! {"
            error[J0001]: malformed floating-point literal
             --> BadExp.java:2:16
              |
            2 |     double d = 1.5e+;
              |                ^^^^^
              |
              = help: provide one or more exponent digits after `e`/`E`, e.g., `1e10`

            error[J0200]: malformed floating-point literal: 1.5e+
             --> BadExp.java:2:16
              |
            2 |     double d = 1.5e+;
              |                ^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_malformed_hex_float_missing_binary_exponent_digits() {
    assert_error_exact(
        "BadHexExp.java",
        indoc! {"
            public class BadHexExp {
                double d = 0x1.0p;
            }
        "},
        indoc! {"
            BadHexExp.java:2: error: malformed floating-point literal
                double d = 0x1.0p;
                           ^
            BadHexExp.java:2: error: malformed floating-point literal: 0x1.0p
                double d = 0x1.0p;
                           ^
            2 errors
        "},
        indoc! {"
            error[J0001]: malformed floating-point literal
             --> BadHexExp.java:2:16
              |
            2 |     double d = 0x1.0p;
              |                ^^^^^^
              |
              = help: provide one or more exponent digits after `p`/`P`, e.g., `0x1.0p2`

            error[J0200]: malformed floating-point literal: 0x1.0p
             --> BadHexExp.java:2:16
              |
            2 |     double d = 0x1.0p;
              |                ^^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_hex_float_missing_p_exponent() {
    assert_error_exact(
        "HexNoP.java",
        indoc! {"
            public class HexNoP {
                double d = 0x1.5;
            }
        "},
        indoc! {"
            HexNoP.java:2: error: malformed floating-point literal: 0x1.5
                double d = 0x1.5;
                           ^
            HexNoP.java:2: error: malformed floating-point literal: hex float requires binary exponent 'p'
                double d = 0x1.5;
                           ^
            2 errors
        "},
        indoc! {"
            error[J0200]: malformed floating-point literal: 0x1.5
             --> HexNoP.java:2:16
              |
            2 |     double d = 0x1.5;
              |                ^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error[J0001]: malformed floating-point literal: hex float requires binary exponent 'p'
             --> HexNoP.java:2:16
              |
            2 |     double d = 0x1.5;
              |                ^^^^^
              |
              = help: add a binary exponent (`p`/`P`) to hexadecimal floating-point literals, e.g., `0x1.0p0`

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_hex_missing_digits() {
    assert_error_exact(
        "EmptyHex.java",
        indoc! {"
            public class EmptyHex {
                int x = 0x;
            }
        "},
        indoc! {"
            EmptyHex.java:2: error: hexadecimal numbers must contain at least one hexadecimal digit
                int x = 0x;
                        ^
            EmptyHex.java:2: error: integer number too large: 0x
                int x = 0x;
                        ^
            2 errors
        "},
        indoc! {"
            error[J0001]: hexadecimal numbers must contain at least one hexadecimal digit
             --> EmptyHex.java:2:13
              |
            2 |     int x = 0x;
              |             ^^
              |
              = help: add one or more hexadecimal digits (`0-9`, `a-f`, `A-F`) after `0x`

            error[J0200]: integer number too large: 0x
             --> EmptyHex.java:2:13
              |
            2 |     int x = 0x;
              |             ^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_binary_missing_digits() {
    assert_error_exact(
        "EmptyBin.java",
        indoc! {"
            public class EmptyBin {
                int x = 0b;
            }
        "},
        indoc! {"
            EmptyBin.java:2: error: binary numbers must contain at least one binary digit
                int x = 0b;
                        ^
            EmptyBin.java:2: error: integer number too large: 0b
                int x = 0b;
                        ^
            2 errors
        "},
        indoc! {"
            error[J0001]: binary numbers must contain at least one binary digit
             --> EmptyBin.java:2:13
              |
            2 |     int x = 0b;
              |             ^^
              |
              = help: add one or more binary digits (`0` or `1`) after `0b`

            error[J0200]: integer number too large: 0b
             --> EmptyBin.java:2:13
              |
            2 |     int x = 0b;
              |             ^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_binary_literal_not_supported_in_java6() {
    assert_error_version_exact(
        "BinJava6.java",
        indoc! {"
            public class BinJava6 {
                int x = 0b1010;
            }
        "},
        SourceVersion::Java6,
        indoc! {"
            BinJava6.java:2: error: binary literals are not supported in -source 6 (use -source 7 or higher)
                int x = 0b1010;
                        ^
            1 error
        "},
        indoc! {"
            error[J0003]: binary literals are not supported in -source 6 (use -source 7 or higher)
             --> BinJava6.java:2:13
              |
            2 |     int x = 0b1010;
              |             ^^^^^^
              |
              = help: compile with `--release 7` or `-source 7` (or higher)

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn lex_underscore_literal_not_supported_in_java6() {
    assert_error_version_exact(
        "UnderJava6.java",
        indoc! {"
            public class UnderJava6 {
                int x = 1_000;
            }
        "},
        SourceVersion::Java6,
        indoc! {"
            UnderJava6.java:2: error: underscores in literals are not supported in -source 6 (use -source 7 or higher)
                int x = 1_000;
                        ^
            1 error
        "},
        indoc! {"
            error[J0003]: underscores in literals are not supported in -source 6 (use -source 7 or higher)
             --> UnderJava6.java:2:13
              |
            2 |     int x = 1_000;
              |             ^^^^^
              |
              = help: compile with `--release 7` or `-source 7` (or higher)

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn lex_illegal_underscores_all_positions() {
    // Trailing underscore on int
    assert_error_exact(
        "UnderTrail.java",
        indoc! {"
            public class UnderTrail {
                int a = 100_;
            }
        "},
        indoc! {"
            UnderTrail.java:2: error: illegal underscore
                int a = 100_;
                        ^
            1 error
        "},
        indoc! {"
            error[J0001]: illegal underscore
             --> UnderTrail.java:2:13
              |
            2 |     int a = 100_;
              |             ^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error: aborting due to 1 previous error
        "},
    );

    // Underscore adjacent to decimal point, hex prefix, binary prefix, suffix, and exponent
    assert_error_exact(
        "UnderMulti.java",
        indoc! {"
            public class UnderMulti {
                int a = 0x_FF;
                int b = 0b_10;
                long c = 10_L;
                double d = 1_.5;
                double e = 1._5;
                double f = 1e_2;
                double g = 1_e2;
            }
        "},
        indoc! {"
            UnderMulti.java:2: error: illegal underscore
                int a = 0x_FF;
                        ^
            UnderMulti.java:3: error: illegal underscore
                int b = 0b_10;
                        ^
            UnderMulti.java:4: error: illegal underscore
                long c = 10_L;
                         ^
            UnderMulti.java:5: error: illegal underscore
                double d = 1_.5;
                           ^
            UnderMulti.java:6: error: illegal underscore
                double e = 1._5;
                           ^
            UnderMulti.java:7: error: illegal underscore
                double f = 1e_2;
                           ^
            UnderMulti.java:8: error: illegal underscore
                double g = 1_e2;
                           ^
            7 errors
        "},
        indoc! {"
            error[J0001]: illegal underscore
             --> UnderMulti.java:2:13
              |
            2 |     int a = 0x_FF;
              |             ^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderMulti.java:3:13
              |
            3 |     int b = 0b_10;
              |             ^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderMulti.java:4:14
              |
            4 |     long c = 10_L;
              |              ^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderMulti.java:5:16
              |
            5 |     double d = 1_.5;
              |                ^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderMulti.java:6:16
              |
            6 |     double e = 1._5;
              |                ^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderMulti.java:7:16
              |
            7 |     double f = 1e_2;
              |                ^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderMulti.java:8:16
              |
            8 |     double g = 1_e2;
              |                ^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error: aborting due to 7 previous errors
        "},
    );
}

#[test]
fn lex_unclosed_char_literal() {
    assert_error_exact(
        "UnclosedChar.java",
        indoc! {"
            public class UnclosedChar {
                char c = 'a
            }
        "},
        indoc! {"
            UnclosedChar.java:2: error: unclosed character literal
                char c = 'a
                         ^
            UnclosedChar.java:2: error: ';' expected
                char c = 'a
                           ^
            2 errors
        "},
        indoc! {"
            error[J0001]: unclosed character literal
             --> UnclosedChar.java:2:14
              |
            2 |     char c = 'a
              |              ^^
              |
              = help: close the character literal with `'` on the same line

            error[J0002]: ';' expected
             --> UnclosedChar.java:2:16
              |
            2 |     char c = 'a
              |                ^
              |
              = help: add a `;` to terminate the statement or declaration
            2 |     char c = 'a;
              |                +

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn lex_unclosed_string_literal() {
    assert_error_exact(
        "UnclosedStr.java",
        indoc! {r#"
            public class UnclosedStr {
                String s = "unterminated;
            }
        "#},
        indoc! {r#"
            UnclosedStr.java:2: error: unclosed string literal
                String s = "unterminated;
                           ^
            UnclosedStr.java:2: error: ';' expected
                String s = "unterminated;
                                         ^
            2 errors
        "#},
        indoc! {r#"
            error[J0001]: unclosed string literal
             --> UnclosedStr.java:2:16
              |
            2 |     String s = "unterminated;
              |                ^^^^^^^^^^^^^^
              |
              = help: close the string literal with `"` on the same line, or use a text block (`"""..."""`) for multi-line strings

            error[J0002]: ';' expected
             --> UnclosedStr.java:2:30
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
}

#[test]
fn lex_illegal_text_block_open_delimiter() {
    assert_error_exact(
        "BadTbOpen.java",
        indoc! {r#"
            public class BadTbOpen {
                String s = """inline""";
            }
        "#},
        indoc! {r#"
            BadTbOpen.java:2: error: illegal text block open delimiter sequence, missing line terminator
                String s = """inline""";
                           ^
            1 error
        "#},
        indoc! {r#"
            error[J0001]: illegal text block open delimiter sequence, missing line terminator
             --> BadTbOpen.java:2:16
              |
            2 |     String s = """inline""";
              |                ^^^
              |
              = help: start the text block content on a new line immediately after `"""`

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn lex_text_block_not_supported_in_java14() {
    assert_error_version_exact(
        "TbJava14.java",
        indoc! {r#"
            public class TbJava14 {
                String s = """
                    hi
                    """;
            }
        "#},
        SourceVersion::Java14,
        indoc! {r#"
            TbJava14.java:2: error: text blocks are not supported in -source 14 (use -source 15 or higher)
                String s = """
                           ^
            1 error
        "#},
        indoc! {r#"
            error[J0003]: text blocks are not supported in -source 14 (use -source 15 or higher)
             --> TbJava14.java:2:16
              |
            2 |     String s = """
              |                ^^^
              |
              = help: compile with `--release 15` or `-source 15` (or higher)

            error: aborting due to 1 previous error
        "#},
    );
}

#[test]
fn lex_illegal_underscores_hex_float_and_suffixes() {
    assert_error_exact(
        "UnderHexFloat.java",
        indoc! {"
            public class UnderHexFloat {
                double a = 0x1.0_p1;
                double b = 0x1.0p_1;
                double c = 0x1.0p+_1;
                float d = 1.5_f;
                double e = 1.5_d;
            }
        "},
        indoc! {"
            UnderHexFloat.java:2: error: illegal underscore
                double a = 0x1.0_p1;
                           ^
            UnderHexFloat.java:3: error: illegal underscore
                double b = 0x1.0p_1;
                           ^
            UnderHexFloat.java:4: error: illegal underscore
                double c = 0x1.0p+_1;
                           ^
            UnderHexFloat.java:5: error: illegal underscore
                float d = 1.5_f;
                          ^
            UnderHexFloat.java:6: error: illegal underscore
                double e = 1.5_d;
                           ^
            5 errors
        "},
        indoc! {"
            error[J0001]: illegal underscore
             --> UnderHexFloat.java:2:16
              |
            2 |     double a = 0x1.0_p1;
              |                ^^^^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderHexFloat.java:3:16
              |
            3 |     double b = 0x1.0p_1;
              |                ^^^^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderHexFloat.java:4:16
              |
            4 |     double c = 0x1.0p+_1;
              |                ^^^^^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderHexFloat.java:5:15
              |
            5 |     float d = 1.5_f;
              |               ^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error[J0001]: illegal underscore
             --> UnderHexFloat.java:6:16
              |
            6 |     double e = 1.5_d;
              |                ^^^^^
              |
              = help: underscores may only appear between digits, not at boundaries or adjacent to `.`, `x`, `b`, `e`, `p`, or suffixes

            error: aborting due to 5 previous errors
        "},
    );
}

#[test]
fn lex_unclosed_text_block() {
    assert_error_exact(
        "UnclosedTb.java",
        indoc! {r#"
            public class UnclosedTb {
                String s = """
                    hello
            }
        "#},
        indoc! {r#"
            UnclosedTb.java:2: error: unclosed text block
                String s = """
                           ^
            UnclosedTb.java:5: error: ';' expected

            ^
            UnclosedTb.java:5: error: '}' expected

            ^
            3 errors
        "#},
        indoc! {r#"
            error[J0001]: unclosed text block
             --> UnclosedTb.java:2:16
              |
            2 | /     String s = """
            3 | |         hello
            4 | | }
              | |_^
              |
              = help: close the text block with `"""`

            error[J0002]: ';' expected
             --> UnclosedTb.java:5:1
              |
            5 | 
              | ^
              |
              = help: add a `;` to terminate the statement or declaration
            5 | ;
              | +

            error[J0002]: '}' expected
             --> UnclosedTb.java:5:1
              |
            5 | 
              | ^
             ::: UnclosedTb.java:1:25
              |
            1 | public class UnclosedTb {
              |                         - unclosed '{' opened here
              |
              = help: add the missing closing '}'

            error: aborting due to 3 previous errors
        "#},
    );
}

#[test]
fn lex_unicode_escape_multiple_u_and_odd_backslashes_invalid() {
    assert_error_exact(
        "MultiU.java",
        indoc! {r#"
            public class MultiU {
                String a = "\uuuu123z";
                String b = "\\\u123z";
                char c = '\u00zz';
            }
        "#},
        indoc! {r#"
            MultiU.java:2: error: illegal escape character: '\u'
                String a = "\uuuu123z";
                           ^
            MultiU.java:2: error: illegal unicode escape
                String a = "\uuuu123z";
                            ^
            MultiU.java:3: error: illegal escape character: '\u'
                String b = "\\\u123z";
                           ^
            MultiU.java:3: error: illegal unicode escape
                String b = "\\\u123z";
                              ^
            MultiU.java:4: error: illegal escape character: '\u'
                char c = '\u00zz';
                         ^
            MultiU.java:4: error: illegal unicode escape
                char c = '\u00zz';
                          ^
            6 errors
        "#},
        indoc! {r#"
            error[J0002]: illegal escape character: '\u'
             --> MultiU.java:2:16
              |
            2 |     String a = "\uuuu123z";
              |                ^^^^^^^^^^^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error[J0001]: illegal unicode escape
             --> MultiU.java:2:17
              |
            2 |     String a = "\uuuu123z";
              |                 ^^^^^^^^^
              |
              = help: Unicode escapes must have exactly four hexadecimal digits: `\uXXXX`

            error[J0002]: illegal escape character: '\u'
             --> MultiU.java:3:16
              |
            3 |     String b = "\\\u123z";
              |                ^^^^^^^^^^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error[J0001]: illegal unicode escape
             --> MultiU.java:3:19
              |
            3 |     String b = "\\\u123z";
              |                   ^^^^^^
              |
              = help: Unicode escapes must have exactly four hexadecimal digits: `\uXXXX`

            error[J0002]: illegal escape character: '\u'
             --> MultiU.java:4:14
              |
            4 |     char c = '\u00zz';
              |              ^^^^^^^^
              |
              = help: use a valid Java escape sequence (`\n`, `\t`, `\r`, `\b`, `\f`, `\\`, `\"`, `\'`, or octal/Unicode)

            error[J0001]: illegal unicode escape
             --> MultiU.java:4:15
              |
            4 |     char c = '\u00zz';
              |               ^^^^^^
              |
              = help: Unicode escapes must have exactly four hexadecimal digits: `\uXXXX`

            error: aborting due to 6 previous errors
        "#},
    );
}

#[test]
fn lex_unclosed_string_with_escaped_quote_and_unclosed_char_escape() {
    assert_error_exact(
        "UnclosedEsc.java",
        indoc! {r#"
            public class UnclosedEsc {
                String s = "escaped\";
                char c = '\';
            }
        "#},
        indoc! {r#"
            UnclosedEsc.java:2: error: unclosed string literal
                String s = "escaped\";
                           ^
            UnclosedEsc.java:2: error: ';' expected
                String s = "escaped\";
                                      ^
            UnclosedEsc.java:3: error: unclosed character literal
                char c = '\';
                         ^
            UnclosedEsc.java:3: error: ';' expected
                char c = '\';
                             ^
            4 errors
        "#},
        indoc! {r#"
            error[J0001]: unclosed string literal
             --> UnclosedEsc.java:2:16
              |
            2 |     String s = "escaped\";
              |                ^^^^^^^^^^^
              |
              = help: close the string literal with `"` on the same line, or use a text block (`"""..."""`) for multi-line strings

            error[J0002]: ';' expected
             --> UnclosedEsc.java:2:27
              |
            2 |     String s = "escaped\";
              |                           ^
              |
              = help: add a `;` to terminate the statement or declaration
            2 |     String s = "escaped\";;
              |                           +

            error[J0001]: unclosed character literal
             --> UnclosedEsc.java:3:14
              |
            3 |     char c = '\';
              |              ^^^^
              |
              = help: close the character literal with `'` on the same line

            error[J0002]: ';' expected
             --> UnclosedEsc.java:3:18
              |
            3 |     char c = '\';
              |                  ^
              |
              = help: add a `;` to terminate the statement or declaration
            3 |     char c = '\';;
              |                  +

            error: aborting due to 4 previous errors
        "#},
    );
}

#[test]
fn lex_malformed_signed_exponents_and_hex_binary_edges() {
    assert_error_exact(
        "BadNums.java",
        indoc! {"
            public class BadNums {
                double a = 1.0e+;
                double b = 1.0E-;
                double c = 0x1.fp-;
                int d = 0X;
                int e = 0B;
            }
        "},
        indoc! {"
            BadNums.java:2: error: malformed floating-point literal
                double a = 1.0e+;
                           ^
            BadNums.java:2: error: malformed floating-point literal: 1.0e+
                double a = 1.0e+;
                           ^
            BadNums.java:3: error: malformed floating-point literal
                double b = 1.0E-;
                           ^
            BadNums.java:3: error: malformed floating-point literal: 1.0E-
                double b = 1.0E-;
                           ^
            BadNums.java:4: error: malformed floating-point literal
                double c = 0x1.fp-;
                           ^
            BadNums.java:4: error: malformed floating-point literal: 0x1.fp-
                double c = 0x1.fp-;
                           ^
            BadNums.java:5: error: hexadecimal numbers must contain at least one hexadecimal digit
                int d = 0X;
                        ^
            BadNums.java:5: error: integer number too large: 0X
                int d = 0X;
                        ^
            BadNums.java:6: error: binary numbers must contain at least one binary digit
                int e = 0B;
                        ^
            BadNums.java:6: error: integer number too large: 0B
                int e = 0B;
                        ^
            10 errors
        "},
        indoc! {"
            error[J0001]: malformed floating-point literal
             --> BadNums.java:2:16
              |
            2 |     double a = 1.0e+;
              |                ^^^^^
              |
              = help: provide one or more exponent digits after `e`/`E`, e.g., `1e10`

            error[J0200]: malformed floating-point literal: 1.0e+
             --> BadNums.java:2:16
              |
            2 |     double a = 1.0e+;
              |                ^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error[J0001]: malformed floating-point literal
             --> BadNums.java:3:16
              |
            3 |     double b = 1.0E-;
              |                ^^^^^
              |
              = help: provide one or more exponent digits after `e`/`E`, e.g., `1e10`

            error[J0200]: malformed floating-point literal: 1.0E-
             --> BadNums.java:3:16
              |
            3 |     double b = 1.0E-;
              |                ^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error[J0001]: malformed floating-point literal
             --> BadNums.java:4:16
              |
            4 |     double c = 0x1.fp-;
              |                ^^^^^^^
              |
              = help: provide one or more exponent digits after `p`/`P`, e.g., `0x1.0p2`

            error[J0200]: malformed floating-point literal: 0x1.fp-
             --> BadNums.java:4:16
              |
            4 |     double c = 0x1.fp-;
              |                ^^^^^^^
              |
              = help: check the magnitude of the floating-point literal (or use `BigDecimal`)

            error[J0001]: hexadecimal numbers must contain at least one hexadecimal digit
             --> BadNums.java:5:13
              |
            5 |     int d = 0X;
              |             ^^
              |
              = help: add one or more hexadecimal digits (`0-9`, `a-f`, `A-F`) after `0x`

            error[J0200]: integer number too large: 0X
             --> BadNums.java:5:13
              |
            5 |     int d = 0X;
              |             ^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error[J0001]: binary numbers must contain at least one binary digit
             --> BadNums.java:6:13
              |
            6 |     int e = 0B;
              |             ^^
              |
              = help: add one or more binary digits (`0` or `1`) after `0b`

            error[J0200]: integer number too large: 0B
             --> BadNums.java:6:13
              |
            6 |     int e = 0B;
              |             ^^
              |
              = help: append `L` for a `long` literal (range of `int` is `-2147483648`..`2147483647`)

            error: aborting due to 10 previous errors
        "},
    );
}

#[test]
fn lex_text_block_opening_spaces_then_non_whitespace() {
    assert_error_exact(
        "BadTbOpenSpaces.java",
        indoc! {r#"
            public class BadTbOpenSpaces {
                String s = """   notAllowed
                    body
                    """;
            }
        "#},
        indoc! {r#"
            BadTbOpenSpaces.java:2: error: illegal text block open delimiter sequence, missing line terminator
                String s = """   notAllowed
                           ^
            1 error
        "#},
        indoc! {r#"
            error[J0001]: illegal text block open delimiter sequence, missing line terminator
             --> BadTbOpenSpaces.java:2:16
              |
            2 |     String s = """   notAllowed
              |                ^^^^^^
              |
              = help: start the text block content on a new line immediately after `"""`

            error: aborting due to 1 previous error
        "#},
    );
}
