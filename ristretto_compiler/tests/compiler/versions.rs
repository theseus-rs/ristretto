//! Source, target, platform API boundaries and launching Java 25 programs.
use crate::harness::{make_compiler, openjdk_25_home};
use ristretto_compiler::{ColorMode, Compiler, ErrorFormat, SourceUnit, SourceVersion};

fn versioned(level: u16, release: bool) -> Compiler {
    let v = SourceVersion::from_major(level).expect("supported version");
    make_compiler(
        v,
        release.then_some(v),
        ErrorFormat::Annotated,
        ColorMode::Never,
    )
    .expect("JDK image")
}

#[test]
fn target_headers_and_legacy_linkage() {
    if openjdk_25_home().is_none() {
        return;
    }
    for level in 0..=25 {
        let source = SourceUnit::new(
            "Ticket.java",
            r#"class Ticket {String label(int i){return "tag"+i;} Class type(){return Ticket.class;}}"#,
        );
        let result = versioned(level, false)
            .compile_sources(&[source])
            .expect("target compilation");
        let bytes = &result.classes["Ticket"];
        assert_eq!(&bytes[..4], b"\xca\xfe\xba\xbe");
        assert_eq!(u16::from_be_bytes([bytes[6], bytes[7]]), 44 + level.max(1));
        let contains = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
        assert_eq!(
            contains(b"java/lang/StringBuffer"),
            level < 5,
            "target {level}"
        );
        assert_eq!(
            contains(b"java/lang/StringBuilder"),
            (5..9).contains(&level),
            "target {level}"
        );
        assert_eq!(
            contains(b"java/lang/invoke/StringConcatFactory"),
            level >= 9,
            "target {level}"
        );
    }
}

#[test]
fn language_boundaries() {
    if openjdk_25_home().is_none() {
        return;
    }
    for (since, diagnostic, source) in [
        (
            5,
            "generics",
            "class Gate<T extends CharSequence>{T value;}",
        ),
        (5, "varargs", "class Gate {void send(String... parts){}}"),
        (
            5,
            "J0210 incompatible types: required `java.lang.Object`, provided `int`",
            "class Gate {Object f(int n){return n;}}",
        ),
        (
            5,
            "J0210 incompatible types: required `int`, provided `java.lang.Integer`",
            "class Gate {int f(Integer x){return x;}}",
        ),
        (
            5,
            "for-each loops",
            "class Gate {void f(int[] v){for(int n:v){}}}",
        ),
        (
            7,
            "diamond operator",
            "class Gate {java.util.Set<Integer> n=new java.util.HashSet<>();}",
        ),
        (
            7,
            "multi-catch statement",
            "class Gate {void f(){try{}catch(RuntimeException | Error e){}}}",
        ),
        (
            8,
            "lambda expressions",
            "class Gate {Runnable noop=()->{};}",
        ),
        (
            8,
            "method references",
            "class Gate {Runnable r=Thread::yield;}",
        ),
        (
            9,
            "variables in try-with-resources",
            "class Gate {void f(AutoCloseable a) throws Exception {try(a){}}}",
        ),
        (
            10,
            "local variable type inference ('var')",
            "class Gate {void f(){var n=1L;}}",
        ),
        (
            11,
            "var in lambda parameters",
            "class Gate {java.util.function.IntUnaryOperator f=(var n)->n;}",
        ),
        (
            14,
            "switch expressions",
            "class Gate {int f(int n){return switch(n){default->2;};}}",
        ),
        (
            15,
            "text blocks are",
            "class Gate {String s=\"\"\"\n one\n \"\"\";}",
        ),
        (16, "records", "record Gate(long stamp){}"),
        (
            16,
            "pattern matching in instanceof",
            "class Gate {boolean f(Object v){return v instanceof Integer i && i>0;}}",
        ),
        (
            17,
            "sealed classes",
            "sealed interface Gate permits One {} final class One implements Gate{}",
        ),
        (
            21,
            "record patterns",
            "record Gate(int x){ boolean f(Object a){return a instanceof Gate(int n);}}",
        ),
        (
            22,
            "J0002 as of release 9, '_' is a keyword, and may not be used as an identifier",
            "class Gate {void f(){int _=3;}}",
        ),
        (
            25,
            "J0102 constructor invocation must be first before Java 25",
            "class Gate {Gate(int n){int i=n; super();}}",
        ),
    ] {
        for level in [since - 1, since] {
            let result =
                versioned(level, false).compile_sources(&[SourceUnit::new("Gate.java", source)]);
            if level < since {
                let rendered = crate::harness::source_error(result);
                let version = if level == 4 {
                    "1.4".to_owned()
                } else {
                    level.to_string()
                };
                let expected = if diagnostic.starts_with('J') {
                    diagnostic.to_owned()
                } else {
                    format!(
                        "J0003 {diagnostic} not supported in -source {version} (use -source {since} or higher)"
                    )
                };
                assert!(rendered.contains("Gate.java:"), "{rendered}");
                assert_eq!(
                    super::messages::rendered_errors(&rendered)
                        .split(" || ")
                        .next(),
                    Some(expected.as_str()),
                    "{source}"
                );
            } else {
                assert!(result.expect(source).classes.contains_key("Gate"));
            }
        }
    }
}

#[test]
fn release_image_apis() {
    if openjdk_25_home().is_none() {
        return;
    }
    for (first, method, expr) in [
        (9, "of(int)", "java.util.Set.of(1)"),
        (11, "repeat(int)", r#""a".repeat(3)"#),
        (16, "toList()", "java.util.stream.Stream.of(1).toList()"),
        (21, "getFirst()", "java.util.List.of(1).getFirst()"),
    ] {
        for level in [first - 1, first] {
            let source = SourceUnit::new(
                "Api.java",
                format!("class Api {{ Object get(){{return {expr};}} }}"),
            );
            let result = versioned(level, true).compile_sources(&[source]);
            if level < first {
                let rendered = crate::harness::source_error(result);
                assert_eq!(
                    super::messages::rendered_errors(&rendered),
                    "J0100 cannot find symbol",
                    "{expr}"
                );
                assert!(
                    rendered.contains("Api.java:")
                        && rendered.contains(&format!("symbol:   method {method}")),
                    "{rendered}"
                );
            } else {
                assert!(result.expect(expr).classes.contains_key("Api"));
            }
        }
    }
}

#[test]
fn wide_locals_and_constant_pool_indices() {
    use std::fmt::Write;
    let Some(home) = openjdk_25_home() else {
        return;
    };
    for n in [127, 128, 254, 255, 256, 257, 320] {
        let mut src = String::from("class Wide { public static void main(String[] args){");
        for i in 0..n {
            write!(src, "String v{i}=\"piece{i}\";").expect("emit local");
        }
        write!(
            src,
            "int last=1; last+=300; System.out.print(v0+v{}+last);}}}}",
            n - 1
        )
        .expect("body");
        let out = versioned(25, false)
            .compile_sources(&[SourceUnit::new("Wide.java", src)])
            .expect("wide class file");
        assert_eq!(
            crate::harness::run_verified(home, &out.classes, "Wide"),
            format!("piece0piece{}301", n - 1)
        );
    }
}

#[test]
fn java_25_units_use_the_right_implicit_scope() {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    for (class, source, expected) in [
        (
            "Brief",
            r#"void main(){ List<String> entries=List.of("iris","fern"); IO.print(entries.size()); }"#,
            "2",
        ),
        (
            "Tools",
            "import module java.base; class Tools { public static void main(String[] a){System.out.print(new TreeSet<>(List.of(4,2)).first());} }",
            "2",
        ),
        (
            "Limited",
            "import module java.base; import java.awt.List; class Limited { public static void main(String[] a){ System.out.print(List.class.getName()); } }",
            "java.awt.List",
        ),
    ] {
        let unit = SourceUnit::new(format!("{class}.java"), source);
        let diagnostic = crate::harness::source_error(
            versioned(24, false).compile_sources(std::slice::from_ref(&unit)),
        );
        let feature = if class == "Brief" {
            "compact source files"
        } else {
            "module import declarations"
        };
        assert_eq!(
            super::messages::rendered_errors(&diagnostic),
            format!("J0003 {feature} not supported in -source 24 (use -source 25 or higher)")
        );
        let out = versioned(25, false).compile_sources(&[unit]).expect(class);
        assert_eq!(
            crate::harness::run_verified(home, &out.classes, class),
            expected
        );
    }
}
