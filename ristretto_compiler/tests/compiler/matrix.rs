//! Generated Java programs with independent acceptance and runtime expectations.

#[path = "annotations.rs"]
mod annotations;
#[path = "binary_metadata.rs"]
mod binary_metadata;
#[path = "compilation_batches.rs"]
mod compilation_batches;
#[path = "control_flow.rs"]
mod control_flow;
#[path = "declarations.rs"]
mod declarations;
#[path = "execution.rs"]
mod execution;
#[path = "expressions.rs"]
mod expressions;
#[path = "generics.rs"]
mod generics;
#[path = "incremental.rs"]
mod incremental;
#[path = "lint.rs"]
mod lint;
#[path = "messages.rs"]
mod messages;
#[path = "patterns.rs"]
mod patterns;
#[path = "syntax.rs"]
mod syntax;
#[path = "versions.rs"]
mod versions;

use crate::harness::{openjdk_25_home, shared_classpath};
use ristretto_compiler::{ColorMode, Compiler, CompilerOptions, Error, ErrorFormat, SourceUnit};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::process::Command;

struct Case {
    id: String,
    source: String,
    error: Option<String>,
    value: Option<String>,
}

#[derive(Default)]
struct Corpus(Vec<Case>);

impl Corpus {
    fn check(&mut self, id: impl Into<String>, source: impl Into<String>, accepts: bool) {
        let id = id.into();
        let error = (!accepts).then(|| messages::expected(&id));
        self.0.push(Case {
            id,
            source: source.into(),
            error,
            value: None,
        });
    }

    fn observe(
        &mut self,
        id: impl Into<String>,
        source: impl Into<String>,
        value: impl Into<String>,
    ) {
        self.0.push(Case {
            id: id.into(),
            source: source.into(),
            error: None,
            value: Some(value.into()),
        });
    }

    fn pair(&mut self, id: &str, template: &str, legal: &str, illegal: &str, diagnostic: &str) {
        assert!(template.contains('#'), "{id} has no insertion point");
        self.check(format!("{id}/legal"), template.replace('#', legal), true);
        self.0.push(Case {
            id: format!("{id}/illegal"),
            source: template.replace('#', illegal),
            error: Some(diagnostic.to_owned()),
            value: None,
        });
    }
}

fn corpus() -> Vec<Case> {
    let mut cases = Corpus::default();
    expressions::generate(&mut cases);
    execution::generate(&mut cases);
    generics::generate(&mut cases);
    syntax::generate(&mut cases);
    declarations::generate(&mut cases);
    annotations::generate(&mut cases);
    control_flow::generate(&mut cases);
    patterns::generate(&mut cases);
    cases.0
}

pub(super) fn sample_negative_oracle_cases(
    max_per_family: usize,
) -> Vec<crate::harness::JavacOracleCase> {
    let mut by_family: BTreeMap<String, usize> = BTreeMap::new();
    let mut out = Vec::new();
    for case in corpus() {
        if case.error.is_none() {
            continue;
        }
        let family = case.id.split_once('/').map_or(case.id.as_str(), |(f, _)| f);
        let count = by_family.entry(family.to_string()).or_insert(0);
        if *count >= max_per_family {
            continue;
        }
        *count += 1;
        out.push(crate::harness::JavacOracleCase {
            id: case.id,
            flags: Vec::new(),
            files: vec![("Probe.java".to_string(), case.source)],
            expect_accept: false,
        });
    }
    out
}

#[test]
fn inventory() {
    let cases = corpus();
    let mut ids = BTreeSet::new();
    let mut sources = BTreeSet::new();
    let mut counts = BTreeMap::new();
    for case in &cases {
        assert!(ids.insert(&case.id), "duplicate condition {}", case.id);
        assert!(
            sources.insert(&case.source),
            "duplicate program {}",
            case.id
        );
        assert!(
            case.value
                .as_ref()
                .is_none_or(|s| !s.is_empty() && case.error.is_none()),
            "invalid observation {}",
            case.id
        );
        assert!(
            case.error.as_ref().is_none_or(|text| !text.is_empty()),
            "empty diagnostic {}",
            case.id
        );
        let (family, _) = case.id.split_once('/').expect("family/condition");
        let count = counts.entry(family).or_insert([0usize; 3]);
        count[usize::from(case.error.is_none()) + usize::from(case.value.is_some())] += 1;
    }
    // Expected rejections, compile-only cases and runtime observations.
    for (family, expected) in [
        ("annotations", [9, 9, 0]),
        ("array-super", [25, 23, 0]),
        ("arrays", [240, 16, 0]),
        ("assignment", [186, 70, 0]),
        ("binary", [2164, 2700, 0]),
        ("bounds", [21, 24, 0]),
        ("boxing", [20, 44, 0]),
        ("capture-null", [0, 13, 0]),
        ("cast", [163, 93, 0]),
        ("comments", [5, 5, 0]),
        ("compound", [1680, 1136, 0]),
        ("constants", [126, 130, 0]),
        ("containment", [106, 63, 0]),
        ("contextual", [5, 75, 0]),
        ("declaration", [31, 31, 0]),
        ("dimensions", [104, 20, 0]),
        ("dispatch", [0, 0, 14]),
        ("execute", [0, 0, 28]),
        ("exhaustive", [15, 17, 0]),
        ("flow", [25, 25, 0]),
        ("grammar", [20, 20, 0]),
        ("index", [24, 24, 0]),
        ("inference", [21, 21, 0]),
        ("invocation", [186, 70, 0]),
        ("join", [66, 30, 0]),
        ("keywords", [11, 16, 0]),
        ("literals", [16, 16, 0]),
        ("modifiers", [63, 33, 0]),
        ("null", [8, 8, 0]),
        ("overload", [0, 0, 9]),
        ("patterns", [13, 13, 0]),
        ("postfix", [4, 28, 0]),
        ("read", [27, 25, 0]),
        ("return", [186, 70, 0]),
        ("sam", [156, 100, 0]),
        ("targets", [52, 12, 0]),
        ("throws", [54, 96, 0]),
        ("type-use", [24, 12, 0]),
        ("unary", [28, 68, 0]),
        ("unicode", [0, 12, 0]),
        ("write", [32, 20, 0]),
    ] {
        assert_eq!(counts.remove(family), Some(expected), "{family}");
    }
    assert!(counts.is_empty(), "uncatalogued families {counts:?}");
    assert_eq!(cases.len(), 11_155);
}

fn put_len(stream: &mut impl Write, len: usize) {
    stream
        .write_all(
            &u32::try_from(len)
                .expect("length fits JVM int")
                .to_be_bytes(),
        )
        .expect("write length");
}

fn put_bytes(stream: &mut impl Write, bytes: &[u8]) {
    put_len(stream, bytes.len());
    stream.write_all(bytes).expect("write payload");
}

fn verify(generate: fn(&mut Corpus)) {
    let Some(home) = openjdk_25_home() else {
        return;
    };
    let compiler = Compiler::with_classpath(
        CompilerOptions {
            java_home: Some(home.clone()),
            error_format: ErrorFormat::Annotated,
            color_mode: ColorMode::Never,
            use_default_class_path: false,
            verify_bytecode: true,
            ..CompilerOptions::default()
        },
        shared_classpath().expect("JDK image"),
    );
    let tmp = tempfile::tempdir().expect("scratch directory");
    let batch = tmp.path().join("cases.bin");
    let mut stream = BufWriter::new(File::create(&batch).expect("create batch"));
    let mut programs = Corpus::default();
    generate(&mut programs);
    let cases = programs.0;
    assert!(!cases.is_empty(), "missing programs");
    put_len(
        &mut stream,
        cases.iter().filter(|case| case.error.is_none()).count(),
    );
    let mut failures = Vec::new();
    let mut class_count = 0;
    for case in &cases {
        let unit = SourceUnit::new("Probe.java", case.source.as_str());
        let result = compiler.compile_sources(&[unit]);
        let classes = match result {
            Ok(out) if case.error.is_none() && out.is_ok() && out.classes.contains_key("Probe") => {
                class_count += out.classes.len();
                out.classes
            }
            Err(Error::CompilationFailed {
                error_count,
                rendered,
            }) if case.error.is_some()
                && error_count > 0
                && rendered.contains("error[J")
                && rendered.contains("Probe.java:") =>
            {
                let expected = case.error.as_deref().expect("negative case");
                let actual = messages::rendered_errors(&rendered);
                if expected != actual {
                    failures.push(format!(
                        "{}: expected {expected}\nactual {actual}\n{}",
                        case.id, case.source
                    ));
                }
                continue;
            }
            other => {
                let reason = match other {
                    Ok(_) if case.error.is_some() => {
                        "expected a source diagnostic but compilation succeeded".to_owned()
                    }
                    Ok(_) => "missing Probe.class or unexpected diagnostics".to_owned(),
                    Err(err) => err.to_string(),
                };
                failures.push(format!("{}: {reason}\n{}", case.id, case.source));
                continue;
            }
        };
        put_bytes(&mut stream, case.id.as_bytes());
        put_bytes(&mut stream, case.source.as_bytes());
        put_bytes(
            &mut stream,
            case.value.as_deref().unwrap_or_default().as_bytes(),
        );
        put_len(&mut stream, classes.len());
        for (name, bytes) in classes {
            put_bytes(&mut stream, name.as_bytes());
            put_bytes(&mut stream, &bytes);
        }
    }
    stream.flush().expect("finish batch");
    drop(stream);
    assert!(
        failures.is_empty(),
        "{} failures\n{}",
        failures.len(),
        failures.join("\n")
    );
    let mut java = Command::new(ristretto_test_util::jdk::tool_path(home, "java"));
    java.args(["-XX:-UsePerfData", "-Xverify:all", "-Xmx256m", "-cp"])
        .arg(tmp.path());
    let helper =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compiler/Verify.java");
    let result = java.arg(helper).arg(&batch).output().expect("JVM verifier");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let observed = cases.iter().filter(|case| case.value.is_some()).count();
    assert_eq!(
        String::from_utf8_lossy(&result.stdout).trim(),
        format!("JVM verified {class_count} classes and executed {observed} observations")
    );
}
