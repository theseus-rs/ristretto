//! Criterion benchmarks for `ristretto_compiler` (`HelloWorld` cold/warm, full JDK 25 runtime
//! source corpus across all runtime modules, and incremental LSP `Workspace` queries).

#![expect(
    clippy::expect_used,
    clippy::print_stderr,
    reason = "benchmarks report setup info and fail fast on unexpected errors"
)]

use ahash::AHashSet;
use criterion::{Criterion, SamplingMode, criterion_group, criterion_main};
use ristretto_compiler::{
    ClassPathIndex, ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit, SourceVersion,
    TargetVersion, TextSize, Workspace,
};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const HELLO_WORLD: &str = include_str!("../../examples/compiler/HelloWorld.java");

/// Collect `<module>/<pkg>/<TopLevelClass>` keys from `jmods/*.jmod` so `lib/src.zip` excludes
/// non-runtime snippets and platform-specific sources unavailable on the current JDK host.
fn collect_jmod_runtime_classes(jdk_home: &Path) -> Option<AHashSet<String>> {
    let jmods_dir = jdk_home.join("jmods");
    let entries = std::fs::read_dir(jmods_dir).ok()?;
    let mut classes = AHashSet::new();
    let mut found_any = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jmod"))
        {
            continue;
        }
        let Some(mod_name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(raw) = std::fs::read(&path) else {
            continue;
        };
        let payload = if raw.starts_with(b"JM") {
            raw.get(4..).unwrap_or(raw.as_slice())
        } else {
            raw.as_slice()
        };
        let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(payload)) else {
            continue;
        };
        found_any = true;
        for i in 0..archive.len() {
            if let Ok(file) = archive.by_index(i)
                && let Ok(name) = file.name()
                && let Some(rest) = name.strip_prefix("classes/")
                && let Some(internal) = rest.strip_suffix(".class")
            {
                let top_level = internal.split('$').next().unwrap_or(internal);
                classes.insert(format!("{mod_name}/{top_level}"));
            }
        }
    }
    found_any.then_some(classes)
}

fn load_jdk_runtime_sources(jdk_home: &Path, virtual_root: &Path) -> Vec<SourceUnit> {
    let src_zip = jdk_home.join("lib").join("src.zip");
    if !src_zip.is_file() {
        return Vec::new();
    }
    let jmod_classes = collect_jmod_runtime_classes(jdk_home);
    let file = std::fs::File::open(&src_zip).expect("open src.zip");
    let mut archive = zip::ZipArchive::new(file).expect("open zip");
    let mut sources = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).expect("entry");
        let name = entry.name().expect("entry name").into_owned();
        if !Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
            || name.contains("/snippet-files/")
            || name.contains("/doc-files/")
            || !name.contains('/')
        {
            continue;
        }
        if let Some(allowed) = &jmod_classes {
            let base = name.strip_suffix(".java").unwrap_or(&name);
            let file_name = name.rsplit('/').next().unwrap_or("");
            if file_name != "module-info.java"
                && file_name != "package-info.java"
                && !allowed.contains(base)
            {
                continue;
            }
        }
        let mut text = String::new();
        entry.read_to_string(&mut text).expect("read");
        sources.push(SourceUnit::new(virtual_root.join(&name), text));
    }
    sources
}

#[expect(
    clippy::too_many_lines,
    reason = "benchmark driver registers HelloWorld, single/multi-file LSP, and JDK 25 corpus groups"
)]
fn bench_compiler(criterion: &mut Criterion) {
    let Some(jdk_home) =
        ristretto_test_util::jdk::find_openjdk_25_home(&["javac"], &["lib/modules"])
    else {
        eprintln!("Skipping ristretto_compiler benchmarks: OpenJDK 25 not found locally");
        return;
    };
    eprintln!("ristretto_compiler benchmark JDK: {}", jdk_home.display());

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        error_format: ErrorFormat::Classic,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };

    // 1. HelloWorld cold (includes opening ClassPathIndex) & warm (reuses ClassPathIndex)
    let mut hello_group = criterion.benchmark_group("ristretto_compiler/hello_world");
    let hello_unit = [SourceUnit::new("HelloWorld.java", HELLO_WORLD)];

    hello_group.bench_function("cold", |b| {
        b.iter(|| {
            let compiler = Compiler::new(opts.clone()).expect("compiler init");
            let out = compiler
                .compile_sources(&hello_unit)
                .expect("HelloWorld compile");
            assert_eq!(out.classes.len(), 1);
        });
    });

    let warm_compiler = Compiler::new(opts.clone()).expect("warm compiler init");
    hello_group.bench_function("warm", |b| {
        b.iter(|| {
            let out = warm_compiler
                .compile_sources(&hello_unit)
                .expect("HelloWorld warm compile");
            assert_eq!(out.classes.len(), 1);
        });
    });
    hello_group.finish();

    // 2. Incremental LSP workspace edit + member completions
    let shared_cp = Arc::new(ClassPathIndex::from_options(&opts).expect("classpath"));
    let mut lsp_group = criterion.benchmark_group("ristretto_compiler/workspace_lsp");
    let edit_a = "public class Main { void f() { String s = \"a\"; s. } }";
    let edit_b = "public class Main { void f() { String s = \"ab\"; s. } }";
    let mut ws = Workspace::with_classpath(opts.clone(), Arc::clone(&shared_cp));
    ws.set_file("Main.java", edit_a);
    let mut toggle = false;
    lsp_group.bench_function("edit_and_complete", |b| {
        b.iter(|| {
            toggle = !toggle;
            let src = if toggle { edit_a } else { edit_b };
            ws.set_file("Main.java", src);
            let snap = ws.analysis();
            let fid = snap.file_id(Path::new("Main.java")).expect("file_id");
            let dot = TextSize::try_from(src.find("s.").expect("dot") + 2).expect("offset");
            let items = snap.completions_at(fid, dot);
            assert_ne!(items, [] as [ristretto_compiler::CompletionItem; 0]);
        });
    });

    // 2b. Realistic 100-file multi-package incremental workspace edit + diagnostics + completion
    let mut large_ws = Workspace::with_classpath(opts.clone(), Arc::clone(&shared_cp));
    for i in 0..100usize {
        let pkg = i / 10;
        let dep = if i > 0 {
            format!("import p{}.Node{};\n", (i - 1) / 10, i - 1)
        } else {
            String::new()
        };
        let src = format!(
            "package p{pkg};\n{dep}public class Node{i} {{\n\
             \x20   public String describe(int x) {{ return String.valueOf(x + {i}); }}\n\
             }}\n"
        );
        large_ws.set_file(format!("p{pkg}/Node{i}.java"), src);
    }
    let mut large_toggle = false;
    lsp_group.bench_function("workspace_100_files_edit_and_complete", |b| {
        b.iter(|| {
            large_toggle = !large_toggle;
            let suffix = if large_toggle { "a" } else { "ab" };
            let src = format!(
                "package p9;\nimport p9.Node98;\npublic class Node99 {{\n\
                 \x20   public void run() {{ String s = \"{suffix}\"; s. }}\n\
                 }}\n"
            );
            large_ws.set_file("p9/Node99.java", &src);
            let snap = large_ws.analysis();
            let fid = snap.file_id(Path::new("p9/Node99.java")).expect("file_id");
            let dot = TextSize::try_from(src.find("s.").expect("dot") + 2).expect("offset");
            let items = snap.completions_at(fid, dot);
            assert_ne!(items, [] as [ristretto_compiler::CompletionItem; 0]);
        });
    });
    lsp_group.finish();

    // 3. Full JDK 25 runtime source corpus (~15,031 files, 70 modules, ~5.09M LOC)
    let virtual_root = PathBuf::from("jdk25_runtime_src");
    let sources = load_jdk_runtime_sources(&jdk_home, &virtual_root);
    if !sources.is_empty() {
        let mut rt_opts = opts;
        rt_opts.module_source_path = vec![virtual_root];
        let mut large_group = criterion.benchmark_group("ristretto_compiler/jdk25_runtime");
        large_group
            .sampling_mode(SamplingMode::Flat)
            .sample_size(10)
            .warm_up_time(Duration::from_secs(5))
            .measurement_time(Duration::from_secs(60));
        large_group.bench_function("compile_all_runtime_sources", |b| {
            b.iter(|| {
                let compiler = Compiler::new(rt_opts.clone()).expect("compiler init");
                let out = compiler
                    .compile_sources(&sources)
                    .expect("JDK 25 runtime compile");
                assert!(out.classes.len() >= sources.len());
            });
        });
        large_group.finish();
    }
}

criterion_group!(benches, bench_compiler);
criterion_main!(benches);
