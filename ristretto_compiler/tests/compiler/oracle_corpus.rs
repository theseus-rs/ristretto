//! Layer 3 real-world corpus verification:
//! 1. Compiles all 1,854 Java files (~556k LOC) of JDK 25 `java.xml` from `lib/src.zip` and
//!    verifies 100% of emitted classfiles via `ClassFile::verify()`.
//! 2. Compiles Ristretto's JLS conformance suite Java fixtures and verifies emitted classfiles.

use crate::harness::{
    openjdk_25_home, shared_classpath, verify_classes_hotspot_batch, verify_module_classes_hotspot,
};
use ristretto_classfile::ClassFile;
use ristretto_compiler::{
    ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion, TargetVersion,
};
use std::collections::{BTreeMap, BTreeSet};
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

fn is_module_source(path: &str) -> bool {
    // Javadoc examples in src.zip are not compilation units of the module.
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
        && !path
            .split('/')
            .any(|part| matches!(part, "snippet-files" | "doc-files"))
}

fn run_java_xml_corpus() {
    let Some(jdk_home) =
        ristretto_test_util::jdk::require_openjdk_25_home(&["javac", "java"], &["lib/src.zip"])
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
            && is_module_source(rel)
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
        java_home: Some(jdk_home.clone()),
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

    // Full bytecode dataflow verification via HotSpot `--patch-module java.xml=<dir> -Xverify:all`.
    let verify_stdout = verify_module_classes_hotspot(&jdk_home, "java.xml", &output.classes);
    assert!(
        verify_stdout.contains("HotSpot verified"),
        "unexpected VerifyModule output: {verify_stdout}"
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
    let support_classes: BTreeMap<String, Vec<u8>> = if support_units.is_empty() {
        BTreeMap::new()
    } else {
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
        support_output.classes
    };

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
    let mut hotspot_batch: Vec<(String, BTreeMap<String, Vec<u8>>)> = Vec::new();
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
                if !out.classes.is_empty() {
                    let mut combined = support_classes.clone();
                    combined.extend(out.classes);
                    hotspot_batch.push((dir.display().to_string(), combined));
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

    // Verify all compiled JLS fixtures through HotSpot `java -Xverify:all` in ONE JVM process.
    let batch_refs: Vec<(&str, &BTreeMap<String, Vec<u8>>)> = hotspot_batch
        .iter()
        .map(|(id, classes)| (id.as_str(), classes))
        .collect();
    verify_classes_hotspot_batch(jdk_home, Some(support_out.path()), &batch_refs);
}

/// Nightly full JDK 25 `lib/src.zip` multi-module corpus compilation + `HotSpot` `-Xverify:all`
/// verification + `.jmod` public class-set ABI parity check.
#[test]
#[ignore = "heavy nightly corpus (~70 JDK modules); run via compiler-nightly CI or --ignored"]
fn corpus_compile_and_verify_jdk25_all_modules() {
    std::thread::Builder::new()
        .name("jdk25-all-modules-corpus".to_string())
        .stack_size(32 * 1024 * 1024)
        .spawn(run_jdk25_all_modules_corpus)
        .expect("spawn thread")
        .join()
        .expect("all-modules corpus thread panicked");
}

fn run_jdk25_all_modules_corpus() {
    let Some(jdk_home) =
        ristretto_test_util::jdk::require_openjdk_25_home(&["javac", "java"], &["lib/src.zip"])
    else {
        return;
    };
    let Some(cp) = shared_classpath() else {
        return;
    };
    let src_zip = jdk_home.join("lib").join("src.zip");
    let file = std::fs::File::open(&src_zip).expect("open lib/src.zip");
    let mut archive = zip::ZipArchive::new(file).expect("open src.zip");
    let mut by_module: BTreeMap<String, Vec<SourceUnit>> = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).expect("zip entry");
        let name = entry.name().expect("zip entry name").into_owned();
        if let Some((module, rel)) = name.split_once('/')
            && is_module_source(rel)
        {
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("read java source");
            by_module
                .entry(module.to_string())
                .or_default()
                .push(SourceUnit::new(rel, text));
        }
    }
    assert!(
        by_module.len() >= 50,
        "expected >= 50 JDK modules in src.zip, found {}",
        by_module.len()
    );

    let mut verified_modules = 0usize;
    let mut total_classes = 0usize;
    let mut compile_failures = Vec::new();
    let mut abi_mismatches = Vec::new();

    for (module, sources) in &by_module {
        let opts = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            error_format: ErrorFormat::Classic,
            color_mode: ColorMode::Never,
            ..CompilerOptions::default()
        };
        let compiler = Compiler::with_classpath(opts, cp.clone());
        match compiler.compile_sources(sources) {
            Ok(out) => {
                for (name, bytes) in &out.classes {
                    ClassFile::from_bytes(bytes.as_slice())
                        .and_then(|cf| cf.verify())
                        .unwrap_or_else(|e| {
                            panic!("{module}/{name}: ClassFile::verify failed: {e}")
                        });
                }
                // Verify via HotSpot --patch-module -Xverify:all for non-base modules (java.base
                // cannot patch core bootstrap VM internals in-place without a full image).
                if module != "java.base" && !out.classes.is_empty() {
                    let _ = verify_module_classes_hotspot(&jdk_home, module, &out.classes);
                }
                // Compare emitted class set against JDK `jmods/<module>.jmod` when present.
                let jmod_path = jdk_home.join("jmods").join(format!("{module}.jmod"));
                if jmod_path.is_file()
                    && let Ok(jmod_bytes) = std::fs::read(&jmod_path)
                    && jmod_bytes.len() > 4
                    && let Ok(mut jmod_zip) =
                        zip::ZipArchive::new(std::io::Cursor::new(&jmod_bytes[4..]))
                {
                    let mut jmod_top_classes: BTreeSet<String> = BTreeSet::new();
                    for idx in 0..jmod_zip.len() {
                        if let Ok(ent) = jmod_zip.by_index(idx)
                            && let Ok(ename) = ent.name()
                            && let Some(stripped) = ename
                                .strip_prefix("classes/")
                                .and_then(|s| s.strip_suffix(".class"))
                            && !stripped.contains('$')
                            && stripped != "module-info"
                        {
                            jmod_top_classes.insert(stripped.replace('/', "."));
                        }
                    }
                    for top in &jmod_top_classes {
                        if !out.classes.contains_key(top) {
                            // Only flag classes whose source exists in src.zip (some JDK classes are build-generated).
                            let expected_src = format!("{}.java", top.replace('.', "/"));
                            if sources.iter().any(|u| {
                                u.path.to_string_lossy().replace('\\', "/") == expected_src
                            }) {
                                abi_mismatches
                                    .push(format!("{module}: missing top-level class {top}"));
                            }
                        }
                    }
                }
                verified_modules += 1;
                total_classes += out.classes.len();
            }
            Err(err) => {
                compile_failures.push(format!("{module} ({} files): {err}", sources.len()));
            }
        }
    }

    assert!(
        compile_failures.is_empty() && abi_mismatches.is_empty(),
        "JDK 25 all-modules corpus: verified {verified_modules}/{} modules ({total_classes} classes); \
         {} compile failures, {} ABI mismatches:\n{}\n{}",
        by_module.len(),
        compile_failures.len(),
        abi_mismatches.len(),
        compile_failures
            .iter()
            .take(15)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n---\n"),
        abi_mismatches
            .iter()
            .take(20)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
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
