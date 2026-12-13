//! Layer 3 real-world corpus verification:
//! 1. Compiles all 1,854 Java files (~556k LOC) of JDK 25 `java.xml` from `lib/src.zip` and
//!    verifies 100% of emitted classfiles via `ClassFile::verify()`.
//! 2. Compiles Ristretto's JLS conformance suite Java fixtures and verifies emitted classfiles.

use crate::harness::{openjdk_25_home, shared_classpath};
use ristretto_classfile::ClassFile;
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion, TargetVersion,
};
use std::io::Read;
use std::path::{Path, PathBuf};

#[test]
fn corpus_compile_and_verify_jdk25_java_xml() {
    std::thread::Builder::new()
        .name("java-xml-corpus".to_string())
        .stack_size(16 * 1024 * 1024)
        .spawn(run_java_xml_corpus)
        .expect("spawn thread")
        .join()
        .expect("java.xml corpus thread panicked");
}

fn run_java_xml_corpus() {
    let Some(jdk_home) =
        ristretto_test_util::jdk::find_openjdk_25_home(&["javac"], &["lib/src.zip"])
    else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };

    let src_zip = jdk_home.join("lib").join("src.zip");
    let file = std::fs::File::open(&src_zip).expect("open lib/src.zip");
    let mut archive = zip::ZipArchive::new(file).expect("open zip archive");
    let mut sources = Vec::new();
    let mut total_lines = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).expect("zip entry");
        let name = entry.name().expect("zip entry name").into_owned();
        if let Some(rel) = name.strip_prefix("java.xml/")
            && Path::new(rel)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
        {
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("read java source");
            total_lines += text.lines().count();
            sources.push(SourceUnit::new(rel, text));
        }
    }
    assert!(
        sources.len() > 1500 && total_lines > 500_000,
        "expected java.xml >1500 files and >500k LOC, found {} files ({total_lines} LOC)",
        sources.len()
    );

    let opts = CompilerOptions {
        java_home: Some(jdk_home),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Classic,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let output = compiler
        .compile_sources(&sources)
        .unwrap_or_else(|e| panic!("java.xml corpus compilation failed:\n{e}"));

    assert!(
        output.classes.len() >= sources.len(),
        "expected at least one class per source file, got {}",
        output.classes.len()
    );

    let mut verify_failures = Vec::new();
    for (name, bytes) in &output.classes {
        match ClassFile::from_bytes(bytes.as_slice()) {
            Ok(cf) => {
                if let Err(err) = cf.verify() {
                    verify_failures.push(format!("{name}: verify failed: {err}"));
                }
            }
            Err(err) => verify_failures.push(format!("{name}: parse failed: {err}")),
        }
    }
    assert!(
        verify_failures.is_empty(),
        "{} java.xml classfile verification failures (first 10):\n{}",
        verify_failures.len(),
        verify_failures
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn corpus_compile_and_verify_ristretto_conformance_jls_fixtures() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf();
    let jls_dir = workspace_root.join("tests").join("conformance").join("jls");
    if !jls_dir.is_dir() {
        return;
    }

    let support_dir = workspace_root
        .join("tests")
        .join("conformance")
        .join("support")
        .join("support");
    let support_out = tempfile::tempdir().expect("tempdir support");
    let mut support_units = Vec::new();
    if support_dir.is_dir() {
        for entry in std::fs::read_dir(&support_dir).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "java") {
                let text = std::fs::read_to_string(&path).expect("read support java");
                let fname = format!(
                    "support/{}",
                    path.file_name().expect("file_name").to_string_lossy()
                );
                support_units.push(SourceUnit::new(fname, text));
            }
        }
    }
    if !support_units.is_empty() {
        let helper_opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        };
        let helper_compiler = Compiler::with_classpath(helper_opts, cp);
        let support_output = helper_compiler
            .compile_sources(&support_units)
            .expect("compile conformance support classes");
        for (binary_name, bytes) in &support_output.classes {
            let rel = format!("{}.class", binary_name.replace('.', "/"));
            let dst = support_out.path().join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(&dst, bytes).expect("write support class");
        }
    }

    let mut opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Classic,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    opts.class_path.push(support_out.path().to_path_buf());
    let compiler = Compiler::new(opts).expect("compiler init");

    let mut fixture_dirs = Vec::new();
    collect_test_java_dirs(&jls_dir, &mut fixture_dirs);
    fixture_dirs.sort();
    assert!(
        !fixture_dirs.is_empty(),
        "expected JLS conformance fixtures under {}",
        jls_dir.display()
    );

    let mut compiled_count = 0usize;
    let mut failures = Vec::new();
    for dir in &fixture_dirs {
        let mut units = Vec::new();
        if let Some(parent) = dir.parent() {
            let suite_support = parent.join("_support");
            if suite_support.is_dir() {
                for entry in std::fs::read_dir(&suite_support)
                    .expect("read_dir")
                    .flatten()
                {
                    let path = entry.path();
                    if path.is_file() && path.extension().is_some_and(|ext| ext == "java") {
                        let text = std::fs::read_to_string(&path).expect("read suite support");
                        let fname = path
                            .file_name()
                            .expect("file_name")
                            .to_string_lossy()
                            .into_owned();
                        units.push(SourceUnit::new(fname, text));
                    }
                }
            }
        }
        for entry in std::fs::read_dir(dir).expect("read_dir").flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|ext| ext == "java") {
                let text = std::fs::read_to_string(&path).expect("read java");
                let fname = path
                    .file_name()
                    .expect("file_name")
                    .to_string_lossy()
                    .into_owned();
                units.push(SourceUnit::new(fname, text));
            }
        }
        if units.is_empty() {
            continue;
        }
        match compiler.compile_sources(&units) {
            Ok(out) => {
                compiled_count += 1;
                for (name, bytes) in &out.classes {
                    if let Err(e) =
                        ClassFile::from_bytes(bytes.as_slice()).and_then(|cf| cf.verify())
                    {
                        failures.push(format!("{}/{name}: {e}", dir.display()));
                    }
                }
            }
            Err(e) => {
                failures.push(format!("{}: {e}", dir.display()));
            }
        }
    }

    assert!(compiled_count > 0, "no JLS fixtures compiled");
    assert!(
        failures.is_empty(),
        "{} JLS conformance fixtures failed (out of {}):\n{}",
        failures.len(),
        fixture_dirs.len(),
        failures
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n---\n")
    );
}

fn collect_test_java_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    if dir.join("Test.java").is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && path.file_name().is_none_or(|n| n != "_support") {
                collect_test_java_dirs(&path, out);
            }
        }
    }
}
