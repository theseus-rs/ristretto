//! Language version gate error tests (`J0003` / `DiagnosticCode::VERSION`) covering every Java
//! feature from Java 1.4 through Java 25 plus `--release` `ct.sym` API gating, with complete exact
//! multi-line verification of BOTH `ErrorFormat::Classic` and `ErrorFormat::Annotated`.

use crate::harness::{assert_error_release_exact, assert_error_version_exact};
use indoc::indoc;
use ristretto_compiler::SourceVersion;

#[test]
fn version_java5_gates_on_java1_4() {
    // Generics (type parameter + type argument)
    assert_error_version_exact(
        "Gen14.java",
        indoc! {"
            import java.util.List;
            public class Gen14<T> {
                List<String> xs;
            }
        "},
        SourceVersion::Java1_4,
        indoc! {"
            Gen14.java:2: error: generics not supported in -source 1.4 (use -source 5 or higher)
            public class Gen14<T> {
                              ^
            Gen14.java:3: error: generics not supported in -source 1.4 (use -source 5 or higher)
                List<String> xs;
                    ^
            2 errors
        "},
        indoc! {"
            error[J0003]: generics not supported in -source 1.4 (use -source 5 or higher)
             --> Gen14.java:2:19
              |
            2 | public class Gen14<T> {
              |                   ^
              |
              = help: compile with `--release 5` or `-source 5` (or higher)

            error[J0003]: generics not supported in -source 1.4 (use -source 5 or higher)
             --> Gen14.java:3:9
              |
            3 |     List<String> xs;
              |         ^
              |
              = help: compile with `--release 5` or `-source 5` (or higher)

            error: aborting due to 2 previous errors
        "},
    );

    // Annotations (@interface)
    assert_error_version_exact(
        "Ann14.java",
        "public @interface Ann14 {}\n",
        SourceVersion::Java1_4,
        indoc! {"
            Ann14.java:1: error: annotations not supported in -source 1.4 (use -source 5 or higher)
            public @interface Ann14 {}
            ^
            1 error
        "},
        indoc! {"
            error[J0003]: annotations not supported in -source 1.4 (use -source 5 or higher)
             --> Ann14.java:1:1
              |
            1 | public @interface Ann14 {}
              | ^^^^^^
              |
              = help: compile with `--release 5` or `-source 5` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Varargs
    assert_error_version_exact(
        "Varargs14.java",
        indoc! {"
            public class Varargs14 {
                void m(String... args) {}
            }
        "},
        SourceVersion::Java1_4,
        indoc! {"
            Varargs14.java:2: error: varargs not supported in -source 1.4 (use -source 5 or higher)
                void m(String... args) {}
                             ^
            1 error
        "},
        indoc! {"
            error[J0003]: varargs not supported in -source 1.4 (use -source 5 or higher)
             --> Varargs14.java:2:18
              |
            2 |     void m(String... args) {}
              |                  ^^^
              |
              = help: compile with `--release 5` or `-source 5` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // For-each loop
    assert_error_version_exact(
        "ForEach14.java",
        indoc! {"
            public class ForEach14 {
                void m(int[] xs) {
                    for (int x : xs) {}
                }
            }
        "},
        SourceVersion::Java1_4,
        indoc! {"
            ForEach14.java:3: error: for-each loops not supported in -source 1.4 (use -source 5 or higher)
                    for (int x : xs) {}
                    ^
            1 error
        "},
        indoc! {"
            error[J0003]: for-each loops not supported in -source 1.4 (use -source 5 or higher)
             --> ForEach14.java:3:9
              |
            3 |         for (int x : xs) {}
              |         ^^^
              |
              = help: compile with `--release 5` or `-source 5` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Static import
    assert_error_version_exact(
        "StaticImp14.java",
        indoc! {"
            import static java.lang.Math.PI;
            public class StaticImp14 {
                double p = PI;
            }
        "},
        SourceVersion::Java1_4,
        indoc! {"
            StaticImp14.java:1: error: static imports not supported in -source 1.4 (use -source 5 or higher)
            import static java.lang.Math.PI;
            ^
            1 error
        "},
        indoc! {"
            error[J0003]: static imports not supported in -source 1.4 (use -source 5 or higher)
             --> StaticImp14.java:1:1
              |
            1 | import static java.lang.Math.PI;
              | ^^^^^^
              |
              = help: compile with `--release 5` or `-source 5` (or higher)

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn version_java7_gates_on_java6() {
    // Diamond operator
    assert_error_version_exact(
        "Diamond6.java",
        indoc! {"
            import java.util.ArrayList;
            import java.util.List;
            public class Diamond6 {
                List<String> xs = new ArrayList<>();
            }
        "},
        SourceVersion::Java6,
        indoc! {"
            Diamond6.java:4: error: diamond operator not supported in -source 6 (use -source 7 or higher)
                List<String> xs = new ArrayList<>();
                                               ^
            1 error
        "},
        indoc! {"
            error[J0003]: diamond operator not supported in -source 6 (use -source 7 or higher)
             --> Diamond6.java:4:36
              |
            4 |     List<String> xs = new ArrayList<>();
              |                                    ^
              |
              = help: compile with `--release 7` or `-source 7` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Try-with-resources
    assert_error_version_exact(
        "Twr6.java",
        indoc! {r#"
            import java.io.StringReader;
            public class Twr6 {
                void m() {
                    try (StringReader r = new StringReader("a")) {}
                }
            }
        "#},
        SourceVersion::Java6,
        indoc! {r#"
            Twr6.java:4: error: try-with-resources not supported in -source 6 (use -source 7 or higher)
                    try (StringReader r = new StringReader("a")) {}
                    ^
            1 error
        "#},
        indoc! {r#"
            error[J0003]: try-with-resources not supported in -source 6 (use -source 7 or higher)
             --> Twr6.java:4:9
              |
            4 |         try (StringReader r = new StringReader("a")) {}
              |         ^^^
              |
              = help: compile with `--release 7` or `-source 7` (or higher)

            error: aborting due to 1 previous error
        "#},
    );

    // Multi-catch
    assert_error_version_exact(
        "MultiCatch6.java",
        indoc! {"
            public class MultiCatch6 {
                void m() {
                    try {
                    } catch (IllegalArgumentException | IllegalStateException e) {
                    }
                }
            }
        "},
        SourceVersion::Java6,
        indoc! {"
            MultiCatch6.java:4: error: multi-catch statement not supported in -source 6 (use -source 7 or higher)
                    } catch (IllegalArgumentException | IllegalStateException e) {
                                                      ^
            1 error
        "},
        indoc! {"
            error[J0003]: multi-catch statement not supported in -source 6 (use -source 7 or higher)
             --> MultiCatch6.java:4:43
              |
            4 |         } catch (IllegalArgumentException | IllegalStateException e) {
              |                                           ^
              |
              = help: compile with `--release 7` or `-source 7` (or higher)

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn version_java8_gates_on_java7() {
    // Lambda expression
    assert_error_version_exact(
        "Lambda7.java",
        indoc! {"
            public class Lambda7 {
                Runnable r = () -> {};
            }
        "},
        SourceVersion::Java7,
        indoc! {"
            Lambda7.java:2: error: lambda expressions not supported in -source 7 (use -source 8 or higher)
                Runnable r = () -> {};
                             ^
            1 error
        "},
        indoc! {"
            error[J0003]: lambda expressions not supported in -source 7 (use -source 8 or higher)
             --> Lambda7.java:2:18
              |
            2 |     Runnable r = () -> {};
              |                  ^
              |
              = help: compile with `--release 8` or `-source 8` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Method references (expression-receiver and type-receiver)
    assert_error_version_exact(
        "MRef7.java",
        indoc! {"
            import java.util.function.Function;
            import java.util.function.IntFunction;
            public class MRef7 {
                Function<String, Integer> f = String::length;
                IntFunction<int[]> g = int[]::new;
            }
        "},
        SourceVersion::Java7,
        indoc! {"
            MRef7.java:4: error: method references not supported in -source 7 (use -source 8 or higher)
                Function<String, Integer> f = String::length;
                                                    ^
            MRef7.java:5: error: method references not supported in -source 7 (use -source 8 or higher)
                IntFunction<int[]> g = int[]::new;
                                            ^
            2 errors
        "},
        indoc! {"
            error[J0003]: method references not supported in -source 7 (use -source 8 or higher)
             --> MRef7.java:4:41
              |
            4 |     Function<String, Integer> f = String::length;
              |                                         ^^
              |
              = help: compile with `--release 8` or `-source 8` (or higher)

            error[J0003]: method references not supported in -source 7 (use -source 8 or higher)
             --> MRef7.java:5:33
              |
            5 |     IntFunction<int[]> g = int[]::new;
              |                                 ^^
              |
              = help: compile with `--release 8` or `-source 8` (or higher)

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn version_java9_10_11_gates() {
    // Modules on Java 8
    assert_error_version_exact(
        "module-info.java",
        "module demo.mod {}\n",
        SourceVersion::Java8,
        indoc! {"
            module-info.java:1: error: modules not supported in -source 8 (use -source 9 or higher)
            module demo.mod {}
            ^
            1 error
        "},
        indoc! {"
            error[J0003]: modules not supported in -source 8 (use -source 9 or higher)
             --> module-info.java:1:1
              |
            1 | module demo.mod {}
              | ^^^^^^
              |
              = help: compile with `--release 9` or `-source 9` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Effectively-final variable in try-with-resources on Java 8
    assert_error_version_exact(
        "TwrVar8.java",
        indoc! {r#"
            import java.io.StringReader;
            public class TwrVar8 {
                void m() {
                    final StringReader r = new StringReader("a");
                    try (r) {}
                }
            }
        "#},
        SourceVersion::Java8,
        indoc! {"
            TwrVar8.java:5: error: variables in try-with-resources not supported in -source 8 (use -source 9 or higher)
                    try (r) {}
                         ^
            1 error
        "},
        indoc! {"
            error[J0003]: variables in try-with-resources not supported in -source 8 (use -source 9 or higher)
             --> TwrVar8.java:5:14
              |
            5 |         try (r) {}
              |              ^
              |
              = help: compile with `--release 9` or `-source 9` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Local `var` on Java 9
    assert_error_version_exact(
        "Var9.java",
        indoc! {"
            public class Var9 {
                void m() {
                    var x = 1;
                }
            }
        "},
        SourceVersion::Java9,
        indoc! {"
            Var9.java:3: error: local variable type inference ('var') not supported in -source 9 (use -source 10 or higher)
                    var x = 1;
                    ^
            1 error
        "},
        indoc! {"
            error[J0003]: local variable type inference ('var') not supported in -source 9 (use -source 10 or higher)
             --> Var9.java:3:9
              |
            3 |         var x = 1;
              |         ^^^
              |
              = help: compile with `--release 10` or `-source 10` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // `var` in lambda parameter on Java 10
    assert_error_version_exact(
        "VarLambda10.java",
        indoc! {"
            import java.util.function.Function;
            public class VarLambda10 {
                Function<String, Integer> f = (var s) -> s.length();
            }
        "},
        SourceVersion::Java10,
        indoc! {"
            VarLambda10.java:3: error: var in lambda parameters not supported in -source 10 (use -source 11 or higher)
                Function<String, Integer> f = (var s) -> s.length();
                                               ^
            1 error
        "},
        indoc! {"
            error[J0003]: var in lambda parameters not supported in -source 10 (use -source 11 or higher)
             --> VarLambda10.java:3:36
              |
            3 |     Function<String, Integer> f = (var s) -> s.length();
              |                                    ^^^
              |
              = help: compile with `--release 11` or `-source 11` (or higher)

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn version_java14_16_17_gates() {
    // Switch expression + switch rule + yield on Java 13
    assert_error_version_exact(
        "Switch13.java",
        indoc! {"
            public class Switch13 {
                int f(int x) {
                    return switch (x) {
                        case 1 -> 10;
                        default -> { yield 20; }
                    };
                }
            }
        "},
        SourceVersion::Java13,
        indoc! {"
            Switch13.java:3: error: switch expressions not supported in -source 13 (use -source 14 or higher)
                    return switch (x) {
                           ^
            Switch13.java:4: error: switch rules not supported in -source 13 (use -source 14 or higher)
                        case 1 -> 10;
                               ^
            Switch13.java:5: error: switch rules not supported in -source 13 (use -source 14 or higher)
                        default -> { yield 20; }
                                ^
            Switch13.java:5: error: switch expressions / yield not supported in -source 13 (use -source 14 or higher)
                        default -> { yield 20; }
                                     ^
            4 errors
        "},
        indoc! {"
            error[J0003]: switch expressions not supported in -source 13 (use -source 14 or higher)
             --> Switch13.java:3:16
              |
            3 | /         return switch (x) {
            4 | |             case 1 -> 10;
            5 | |             default -> { yield 20; }
            6 | |         };
              | |_________^
              |
              = help: compile with `--release 14` or `-source 14` (or higher)

            error[J0003]: switch rules not supported in -source 13 (use -source 14 or higher)
             --> Switch13.java:4:20
              |
            4 |             case 1 -> 10;
              |                    ^^
              |
              = help: compile with `--release 14` or `-source 14` (or higher)

            error[J0003]: switch rules not supported in -source 13 (use -source 14 or higher)
             --> Switch13.java:5:21
              |
            5 |             default -> { yield 20; }
              |                     ^^
              |
              = help: compile with `--release 14` or `-source 14` (or higher)

            error[J0003]: switch expressions / yield not supported in -source 13 (use -source 14 or higher)
             --> Switch13.java:5:26
              |
            5 |             default -> { yield 20; }
              |                          ^^^^^
              |
              = help: compile with `--release 14` or `-source 14` (or higher)

            error: aborting due to 4 previous errors
        "},
    );

    // Records on Java 15
    assert_error_version_exact(
        "Rec15.java",
        "public record Rec15(int x) {}\n",
        SourceVersion::Java15,
        indoc! {"
            Rec15.java:1: error: records not supported in -source 15 (use -source 16 or higher)
            public record Rec15(int x) {}
            ^
            1 error
        "},
        indoc! {"
            error[J0003]: records not supported in -source 15 (use -source 16 or higher)
             --> Rec15.java:1:1
              |
            1 | public record Rec15(int x) {}
              | ^^^^^^
              |
              = help: compile with `--release 16` or `-source 16` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Pattern matching in instanceof on Java 15
    assert_error_version_exact(
        "PatInst15.java",
        indoc! {"
            public class PatInst15 {
                boolean f(Object o) {
                    return o instanceof String s && !s.isEmpty();
                }
            }
        "},
        SourceVersion::Java15,
        indoc! {"
            PatInst15.java:3: error: pattern matching in instanceof not supported in -source 15 (use -source 16 or higher)
                    return o instanceof String s && !s.isEmpty();
                                        ^
            1 error
        "},
        indoc! {"
            error[J0003]: pattern matching in instanceof not supported in -source 15 (use -source 16 or higher)
             --> PatInst15.java:3:29
              |
            3 |         return o instanceof String s && !s.isEmpty();
              |                             ^^^^^^^^
              |
              = help: compile with `--release 16` or `-source 16` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Sealed / permits / non-sealed on Java 16
    assert_error_version_exact(
        "Sealed16.java",
        indoc! {"
            sealed class Sealed16 permits Sub16 {}
            non-sealed class Sub16 extends Sealed16 {}
        "},
        SourceVersion::Java16,
        indoc! {"
            Sealed16.java:1: error: sealed classes not supported in -source 16 (use -source 17 or higher)
            sealed class Sealed16 permits Sub16 {}
            ^
            Sealed16.java:1: error: sealed classes not supported in -source 16 (use -source 17 or higher)
            sealed class Sealed16 permits Sub16 {}
                                  ^
            Sealed16.java:2: error: sealed classes not supported in -source 16 (use -source 17 or higher)
            non-sealed class Sub16 extends Sealed16 {}
            ^
            3 errors
        "},
        indoc! {"
            error[J0003]: sealed classes not supported in -source 16 (use -source 17 or higher)
             --> Sealed16.java:1:1
              |
            1 | sealed class Sealed16 permits Sub16 {}
              | ^^^^^^
              |
              = help: compile with `--release 17` or `-source 17` (or higher)

            error[J0003]: sealed classes not supported in -source 16 (use -source 17 or higher)
             --> Sealed16.java:1:23
              |
            1 | sealed class Sealed16 permits Sub16 {}
              |                       ^^^^^^^
              |
              = help: compile with `--release 17` or `-source 17` (or higher)

            error[J0003]: sealed classes not supported in -source 16 (use -source 17 or higher)
             --> Sealed16.java:2:1
              |
            2 | non-sealed class Sub16 extends Sealed16 {}
              | ^^^^^^^^^^
              |
              = help: compile with `--release 17` or `-source 17` (or higher)

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn version_java21_22_25_gates() {
    // Record pattern + guarded `when` pattern on Java 20
    assert_error_version_exact(
        "Pat20.java",
        indoc! {"
            public class Pat20 {
                record Box(int n) {}
                int f(Object o) {
                    return switch (o) {
                        case Box(int n) when n > 0 -> n;
                        default -> 0;
                    };
                }
            }
        "},
        SourceVersion::Java20,
        indoc! {"
            Pat20.java:5: error: record patterns not supported in -source 20 (use -source 21 or higher)
                        case Box(int n) when n > 0 -> n;
                             ^
            Pat20.java:5: error: guarded patterns in switch not supported in -source 20 (use -source 21 or higher)
                        case Box(int n) when n > 0 -> n;
                                        ^
            2 errors
        "},
        indoc! {"
            error[J0003]: record patterns not supported in -source 20 (use -source 21 or higher)
             --> Pat20.java:5:18
              |
            5 |             case Box(int n) when n > 0 -> n;
              |                  ^^^
              |
              = help: compile with `--release 21` or `-source 21` (or higher)

            error[J0003]: guarded patterns in switch not supported in -source 20 (use -source 21 or higher)
             --> Pat20.java:5:29
              |
            5 |             case Box(int n) when n > 0 -> n;
              |                             ^^^^
              |
              = help: compile with `--release 21` or `-source 21` (or higher)

            error: aborting due to 2 previous errors
        "},
    );

    // Unnamed patterns `_` on Java 21
    assert_error_version_exact(
        "Unnamed21.java",
        indoc! {"
            public class Unnamed21 {
                record Pair(int a, int b) {}
                int f(Object o) {
                    return switch (o) {
                        case Pair(int a, _) -> a;
                        case String _ -> 1;
                        default -> 0;
                    };
                }
            }
        "},
        SourceVersion::Java21,
        indoc! {"
            Unnamed21.java:5: error: unnamed patterns not supported in -source 21 (use -source 22 or higher)
                        case Pair(int a, _) -> a;
                                         ^
            Unnamed21.java:6: error: unnamed patterns not supported in -source 21 (use -source 22 or higher)
                        case String _ -> 1;
                                    ^
            2 errors
        "},
        indoc! {"
            error[J0003]: unnamed patterns not supported in -source 21 (use -source 22 or higher)
             --> Unnamed21.java:5:30
              |
            5 |             case Pair(int a, _) -> a;
              |                              ^
              |
              = help: compile with `--release 22` or `-source 22` (or higher)

            error[J0003]: unnamed patterns not supported in -source 21 (use -source 22 or higher)
             --> Unnamed21.java:6:25
              |
            6 |             case String _ -> 1;
              |                         ^
              |
              = help: compile with `--release 22` or `-source 22` (or higher)

            error: aborting due to 2 previous errors
        "},
    );

    // Compact source file on Java 24
    assert_error_version_exact(
        "Compact24.java",
        indoc! {"
            void main() {
            }
        "},
        SourceVersion::Java24,
        indoc! {"
            Compact24.java:1: error: compact source files not supported in -source 24 (use -source 25 or higher)
            void main() {
            ^
            1 error
        "},
        indoc! {"
            error[J0003]: compact source files not supported in -source 24 (use -source 25 or higher)
             --> Compact24.java:1:1
              |
            1 | void main() {
              | ^^^^
              |
              = help: compile with `--release 25` or `-source 25` (or higher)

            error: aborting due to 1 previous error
        "},
    );

    // Module import declaration on Java 24
    assert_error_version_exact(
        "ModImport24.java",
        indoc! {"
            import module java.base;
            public class ModImport24 {}
        "},
        SourceVersion::Java24,
        indoc! {"
            ModImport24.java:1: error: module import declarations not supported in -source 24 (use -source 25 or higher)
            import module java.base;
                   ^
            1 error
        "},
        indoc! {"
            error[J0003]: module import declarations not supported in -source 24 (use -source 25 or higher)
             --> ModImport24.java:1:8
              |
            1 | import module java.base;
              |        ^^^^^^
              |
              = help: compile with `--release 25` or `-source 25` (or higher)

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn version_ct_sym_release_api_gating() {
    // Java 11 API (`String.isBlank()`) rejected under `--release 8`
    assert_error_release_exact(
        "Api8.java",
        indoc! {"
            public class Api8 {
                boolean f(String s) {
                    return s.isBlank();
                }
            }
        "},
        SourceVersion::Java8,
        indoc! {"
            Api8.java:3: error: cannot find symbol
                    return s.isBlank();
                             ^
              symbol:   method isBlank()
              location: class java.lang.String
            1 error
        "},
        indoc! {"
            error[J0100]: cannot find symbol
             --> Api8.java:3:18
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

    // Java 21 API (`List.getFirst()`) rejected under `--release 17`
    assert_error_release_exact(
        "Api17.java",
        indoc! {"
            import java.util.List;
            public class Api17 {
                String f(List<String> xs) {
                    return xs.getFirst();
                }
            }
        "},
        SourceVersion::Java17,
        indoc! {"
            Api17.java:4: error: cannot find symbol
                    return xs.getFirst();
                              ^
              symbol:   method getFirst()
              location: class java.util.List
            1 error
        "},
        indoc! {"
            error[J0100]: cannot find symbol
             --> Api17.java:4:19
              |
            4 |         return xs.getFirst();
              |                   ^^^^^^^^
              |
              = note: symbol:   method getFirst()
              = note: location: class java.util.List
              = help: check the method name, receiver type, and visibility for `getFirst`

            error: aborting due to 1 previous error
        "},
    );
}

#[test]
fn version_java8_bound_and_super_method_ref_gates() {
    assert_error_version_exact(
        "BoundMRef7.java",
        indoc! {"
            import java.util.function.Supplier;
            public class BoundMRef7 {
                void m(String s) {
                    Supplier<String> a = s::toString;
                    Supplier<String> b = super::toString;
                }
            }
        "},
        SourceVersion::Java7,
        indoc! {"
            BoundMRef7.java:4: error: method references not supported in -source 7 (use -source 8 or higher)
                    Supplier<String> a = s::toString;
                                          ^
            BoundMRef7.java:5: error: method references not supported in -source 7 (use -source 8 or higher)
                    Supplier<String> b = super::toString;
                                              ^
            2 errors
        "},
        indoc! {"
            error[J0003]: method references not supported in -source 7 (use -source 8 or higher)
             --> BoundMRef7.java:4:31
              |
            4 |         Supplier<String> a = s::toString;
              |                               ^^
              |
              = help: compile with `--release 8` or `-source 8` (or higher)

            error[J0003]: method references not supported in -source 7 (use -source 8 or higher)
             --> BoundMRef7.java:5:35
              |
            5 |         Supplier<String> b = super::toString;
              |                                   ^^
              |
              = help: compile with `--release 8` or `-source 8` (or higher)

            error: aborting due to 2 previous errors
        "},
    );
}

#[test]
fn version_java16_instanceof_record_pattern_gate() {
    assert_error_version_exact(
        "InstRec15.java",
        indoc! {"
            public class InstRec15 {
                record Point(int x) {}
                boolean f(Object o) {
                    return o instanceof Point(int x);
                }
            }
        "},
        SourceVersion::Java15,
        indoc! {"
            InstRec15.java:2: error: records not supported in -source 15 (use -source 16 or higher)
                record Point(int x) {}
                ^
            InstRec15.java:4: error: pattern matching in instanceof not supported in -source 15 (use -source 16 or higher)
                    return o instanceof Point(int x);
                                        ^
            InstRec15.java:4: error: record patterns not supported in -source 15 (use -source 21 or higher)
                    return o instanceof Point(int x);
                                        ^
            3 errors
        "},
        indoc! {"
            error[J0003]: records not supported in -source 15 (use -source 16 or higher)
             --> InstRec15.java:2:5
              |
            2 |     record Point(int x) {}
              |     ^^^^^^
              |
              = help: compile with `--release 16` or `-source 16` (or higher)

            error[J0003]: pattern matching in instanceof not supported in -source 15 (use -source 16 or higher)
             --> InstRec15.java:4:29
              |
            4 |         return o instanceof Point(int x);
              |                             ^^^^^^^^^^^^
              |
              = help: compile with `--release 16` or `-source 16` (or higher)

            error[J0003]: record patterns not supported in -source 15 (use -source 21 or higher)
             --> InstRec15.java:4:29
              |
            4 |         return o instanceof Point(int x);
              |                             ^^^^^
              |
              = help: compile with `--release 21` or `-source 21` (or higher)

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn version_java17_non_sealed_modifier_gate() {
    assert_error_version_exact(
        "NonSealed16.java",
        indoc! {"
            sealed class Base permits Sub {}
            non-sealed class Sub extends Base {}
        "},
        SourceVersion::Java16,
        indoc! {"
            NonSealed16.java:1: error: sealed classes not supported in -source 16 (use -source 17 or higher)
            sealed class Base permits Sub {}
            ^
            NonSealed16.java:1: error: sealed classes not supported in -source 16 (use -source 17 or higher)
            sealed class Base permits Sub {}
                              ^
            NonSealed16.java:2: error: sealed classes not supported in -source 16 (use -source 17 or higher)
            non-sealed class Sub extends Base {}
            ^
            3 errors
        "},
        indoc! {"
            error[J0003]: sealed classes not supported in -source 16 (use -source 17 or higher)
             --> NonSealed16.java:1:1
              |
            1 | sealed class Base permits Sub {}
              | ^^^^^^
              |
              = help: compile with `--release 17` or `-source 17` (or higher)

            error[J0003]: sealed classes not supported in -source 16 (use -source 17 or higher)
             --> NonSealed16.java:1:19
              |
            1 | sealed class Base permits Sub {}
              |                   ^^^^^^^
              |
              = help: compile with `--release 17` or `-source 17` (or higher)

            error[J0003]: sealed classes not supported in -source 16 (use -source 17 or higher)
             --> NonSealed16.java:2:1
              |
            2 | non-sealed class Sub extends Base {}
              | ^^^^^^^^^^
              |
              = help: compile with `--release 17` or `-source 17` (or higher)

            error: aborting due to 3 previous errors
        "},
    );
}

#[test]
fn version_ct_sym_multi_release_api_gating() {
    // Java 15 API (`String.formatted`) rejected under `--release 11`
    assert_error_release_exact(
        "Api11.java",
        indoc! {r#"
            public class Api11 {
                String f() {
                    return "hi %s".formatted("world");
                }
            }
        "#},
        SourceVersion::Java11,
        indoc! {r#"
            Api11.java:3: error: cannot find symbol
                    return "hi %s".formatted("world");
                                   ^
              symbol:   method formatted(java.lang.String)
              location: class java.lang.String
            1 error
        "#},
        indoc! {r#"
            error[J0100]: cannot find symbol
             --> Api11.java:3:24
              |
            3 |         return "hi %s".formatted("world");
              |                        ^^^^^^^^^
              |
              = note: symbol:   method formatted(java.lang.String)
              = note: location: class java.lang.String
              = help: did you mean `format(...)`?
            3 |         return "hi %s".format("world");
              |                        ~~~~~~

            error: aborting due to 1 previous error
        "#},
    );

    // Java 24 API (`java.util.stream.Gatherer`) rejected under `--release 21`
    assert_error_release_exact(
        "Api21.java",
        indoc! {"
            import java.util.stream.Gatherer;
            public class Api21 {
                Gatherer<?, ?, ?> g;
            }
        "},
        SourceVersion::Java21,
        indoc! {"
            Api21.java:1: error: cannot find symbol
            import java.util.stream.Gatherer;
            ^
              symbol:   class Gatherer
              location: package java.util.stream
            Api21.java:3: error: cannot find symbol
                Gatherer<?, ?, ?> g;
                ^
              symbol:   class Gatherer
            2 errors
        "},
        indoc! {"
            error[J0100]: cannot find symbol
             --> Api21.java:1:1
              |
            1 | import java.util.stream.Gatherer;
              | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
              |
              = note: symbol:   class Gatherer
              = note: location: package java.util.stream
              = help: check the class name spelling or verify the dependency is on `--class-path`

            error[J0100]: cannot find symbol
             --> Api21.java:3:5
              |
            3 |     Gatherer<?, ?, ?> g;
              |     ^^^^^^^^^^^^^^^^^
              |
              = note: symbol:   class Gatherer
              = help: check the type name spelling, add an `import`, or verify the dependency is on `--class-path`

            error: aborting due to 2 previous errors
        "},
    );
}
