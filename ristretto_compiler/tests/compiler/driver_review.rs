//! Driver, class path and incremental analysis regressions.
use crate::harness::{assert_compiles_ok, openjdk_25_home, shared_classpath, source_error};
use ristretto_compiler::{
    AnnotationProcessorHost, Compiler, CompilerOptions, Error, FileId, SourceUnit, Workspace,
    ast::CompilationUnit, classpath::BinaryClassInfo,
};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use zip::write::SimpleFileOptions;

fn write(dir: &Path, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, data).expect("write fixture");
    path
}

fn jar(path: &Path, entries: &[(&str, &[u8])]) {
    let date = zip::DateTime::from_date_and_time(2001, 1, 1, 0, 0, 0).expect("zip timestamp");
    jar_at(path, entries, date);
}

fn jar_at(path: &Path, entries: &[(&str, &[u8])], date: zip::DateTime) {
    let mut zip = zip::ZipWriter::new(fs::File::create(path).expect("jar"));
    for (name, bytes) in entries {
        zip.start_file(*name, SimpleFileOptions::default().last_modified_time(date))
            .expect("entry");
        zip.write_all(bytes).expect("data");
    }
    zip.finish().expect("finish");
}

fn options() -> CompilerOptions {
    CompilerOptions {
        use_default_class_path: false,
        ..CompilerOptions::default()
    }
}

fn compiler(opts: CompilerOptions) -> Compiler {
    let cp = shared_classpath()
        .expect("JDK")
        .with_user_classpath(&opts)
        .expect("index");
    Compiler::with_classpath(opts, Arc::new(cp))
}

const LIB: &str = "package p; public class Lib { public static int value(){return 1;} }";
const CLIENT: &str = "class Client { int x = p.Lib.value(); }";

fn binary_lib() -> Option<Vec<u8>> {
    let mut classes = assert_compiles_ok(&[("p/Lib.java", LIB)])?;
    assert!(classes.contains_key("p.Lib"));
    classes.remove("p.Lib")
}

fn client(c: &Compiler) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
    c.compile_sources(&[SourceUnit::new("Client.java", CLIENT)])
}

#[test]
fn resolved_module_precedes_class_path() {
    let Some(lib) = binary_lib() else { return };
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    write(dir, "cp/p/Lib.class", lib);
    let classes = assert_compiles_ok(&[
        ("module-info.java", "module mlib { exports p; }"),
        (
            "p/Lib.java",
            "package p; public class Lib { public static long value(){return 1;} }",
        ),
    ])
    .expect("module");
    write(dir, "mods/mlib/module-info.class", &classes["module-info"]);
    write(dir, "mods/mlib/p/Lib.class", &classes["p.Lib"]);
    let mut opts = CompilerOptions {
        class_path: vec![dir.join("cp")],
        module_path: vec![dir.join("mods")],
        ..options()
    };
    client(&compiler(opts.clone())).expect("unresolved module must not shadow classpath");
    opts.add_modules.push("mlib".into());
    assert!(source_error(client(&compiler(opts))).contains("long cannot be converted to int"));
}

#[test]
fn binary_name_must_match_lookup() {
    let Some(lib) = binary_lib() else { return };
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "p/Foo.class", lib);
    let c = compiler(CompilerOptions {
        class_path: vec![temp.path().to_owned()],
        ..options()
    });
    source_error(
        c.compile_sources(&[SourceUnit::new("Client.java", CLIENT.replace("Lib", "Foo"))]),
    );
    assert!(c.classpath().load_class("p/Foo").is_none());
}

#[test]
fn ordinary_sourcepath_enters_module_descriptor() {
    if shared_classpath().is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    write(dir, "src/module-info.java", "module example {}");
    let src = write(
        dir,
        "src/p/Test.java",
        "package p; class Test {java.sql.Connection db;}",
    );
    let c = compiler(CompilerOptions {
        source_path: vec![dir.join("src")],
        output_dir: Some(dir.join("out")),
        source_files: vec![src.clone()],
        ..options()
    });
    assert!(source_error(c.compile_files()).contains("java.sql"));
    fs::write(src, "package p; class Test {}").expect("edit");
    c.compile_files_fast_exit().expect("module");
    assert!(dir.join("out/module-info.class").exists());
}

#[test]
fn module_descriptor_diagnostics_follow_package_membership() {
    let Some(cp) = shared_classpath() else { return };
    for directive in ["exports", "opens"] {
        let mut ws = Workspace::with_classpath(options(), cp.clone());
        ws.set_file(
            "module-info.java",
            format!("module example {{ {directive} p; }}"),
        );
        for present in [false, true, false, true] {
            if present {
                ws.set_file("p/X.java", "package p; public class X {}");
            } else {
                ws.remove_file(Path::new("p/X.java"));
            }
            let a = ws.analysis();
            assert_eq!(
                a.all_diagnostics().is_empty(),
                present,
                "{directive}: {:?}",
                a.all_diagnostics()
            );
        }
    }
}

fn change_return_type(ws: &mut Workspace, client: &str) {
    ws.set_file("Client.java", client);
    for ty in ["int", "long", "int"] {
        ws.set_file(
            "Item.java",
            format!("public class Item {{public {ty} get(){{return 1;}}}}"),
        );
        let a = ws.analysis();
        let errors = a.diagnostics(a.file_id(Path::new("Client.java")).expect("id"));
        assert_eq!(errors.len(), usize::from(ty == "long"), "{ty}: {errors:?}");
        if ty == "long" {
            assert!(
                errors[0]
                    .message
                    .contains("long cannot be converted to int")
            );
        }
    }
}

#[test]
fn incremental_decodes_identifier_escapes() {
    let Some(cp) = shared_classpath() else { return };
    let mut ws = Workspace::with_classpath(options(), cp);
    change_return_type(&mut ws, r"class Client {int x=new \u0049tem().get();}");
}

#[test]
fn incremental_tracks_types_reached_through_binaries() {
    let Some(classes) = assert_compiles_ok(&[
        (
            "Factory.java",
            "public class Factory {public static Item item(){return null;}}",
        ),
        ("Item.java", "public class Item {}"),
    ]) else {
        return;
    };
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "Factory.class", &classes["Factory"]);
    let opts = CompilerOptions {
        class_path: vec![temp.path().to_owned()],
        ..options()
    };
    let mut ws = Workspace::with_classpath(opts.clone(), compiler(opts).classpath().clone());
    change_return_type(
        &mut ws,
        "class Client { int f(){return Factory.item().get();}}",
    );
}

fn invalid_version(minor: u16, major: u16) {
    let Some(mut bytes) = binary_lib() else {
        return;
    };
    bytes[4..6].copy_from_slice(&minor.to_be_bytes());
    bytes[6..8].copy_from_slice(&major.to_be_bytes());
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "p/Lib.class", bytes);
    source_error(client(&compiler(CompilerOptions {
        class_path: vec![temp.path().to_owned()],
        ..options()
    })));
}

#[test]
fn reject_future_class_version() {
    invalid_version(0, 100);
}
#[test]
fn reject_preview_without_opt_in() {
    invalid_version(65535, 69);
}

#[test]
fn malformed_first_definition_is_not_skipped() {
    let Some(bytes) = binary_lib() else { return };
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    write(dir, "cp/p/Lib.class", bytes);
    write(dir, "bad/p/Lib.class", b"bad");
    jar(&dir.join("bad.jar"), &[("p/Lib.class", b"bad")]);
    for bad in ["bad", "bad.jar"] {
        source_error(client(&compiler(CompilerOptions {
            class_path: vec![dir.join(bad), dir.join("cp")],
            ..options()
        })));
    }
}

#[test]
fn loose_module_path_classes_are_not_classpath_entries() {
    let Some(bytes) = binary_lib() else { return };
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "p/Lib.class", bytes);
    source_error(client(&compiler(CompilerOptions {
        module_path: vec![temp.path().to_owned()],
        ..options()
    })));
}

#[test]
fn duplicate_modules_in_directory() {
    let Some(classes) = assert_compiles_ok(&[
        ("module-info.java", "module mlib { exports p; }"),
        ("p/Lib.java", LIB),
    ]) else {
        return;
    };
    let temp = tempfile::tempdir().expect("tempdir");
    for name in ["a.jar", "b.jar"] {
        jar(
            &temp.path().join(name),
            &[
                ("module-info.class", &classes["module-info"]),
                ("p/Lib.class", &classes["p.Lib"]),
            ],
        );
    }
    let opts = CompilerOptions {
        module_path: vec![temp.path().to_owned()],
        add_modules: vec!["mlib".into()],
        ..options()
    };
    assert!(
        matches!(shared_classpath().expect("cp").with_user_classpath(&opts),Err(Error::InvalidOption(msg)) if msg.contains("mlib"))
    );
}

#[test]
fn independent_module_graphs_can_export_same_package() {
    if shared_classpath().is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let mut opts = CompilerOptions {
        module_source_path: vec![dir.join("src")],
        output_dir: Some(dir.join("out")),
        ..options()
    };
    for name in ["alpha", "beta"] {
        write(
            dir,
            &format!("src/{name}/module-info.java"),
            format!("module {name} {{exports common;}}"),
        );
        write(
            dir,
            &format!("src/{name}/common/Lib.java"),
            format!("package common; public class Lib {{public static int {name}(){{return 1;}}}}"),
        );
        write(
            dir,
            &format!("src/{name}.client/module-info.java"),
            format!("module {name}.client {{requires {name};}}"),
        );
        opts.source_files.push(write(
            dir,
            &format!("src/{name}.client/pkg/Client.java"),
            format!("package pkg; public class Client {{int v=common.Lib.{name}();}}"),
        ));
    }
    compiler(opts).compile_files().expect("disjoint exports");
    for name in ["alpha", "beta"] {
        assert!(dir.join(format!("out/{name}/common/Lib.class")).exists());
    }
}

#[test]
fn reject_two_descriptors_for_one_output() {
    if shared_classpath().is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let opts = CompilerOptions {
        output_dir: Some(dir.join("out")),
        source_files: vec![
            write(dir, "a/module-info.java", "module a {}"),
            write(dir, "b/module-info.java", "module b {}"),
        ],
        ..options()
    };
    let c = compiler(opts);
    assert!(c.compile_files().is_err());
    assert!(c.compile_files_fast_exit().is_err());
    assert!(!dir.join("out/module-info.class").exists());
}

#[test]
fn prefer_newer_uses_entry_timestamps() {
    let Some(bytes) = binary_lib() else { return };
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let old = b"package p; public class Lib { public static long value(){return 1;} }";
    let file = write(dir, "bin/p/Lib.class", &bytes);
    let middle = std::time::UNIX_EPOCH + std::time::Duration::from_mins(25_000_000);
    fs::File::options()
        .write(true)
        .open(file)
        .expect("open")
        .set_modified(middle)
        .expect("timestamp");
    jar(&dir.join("src.jar"), &[("p/Lib.java", old)]);
    let opts = CompilerOptions {
        class_path: vec![dir.join("bin")],
        source_path: vec![dir.join("src.jar")],
        ..options()
    };
    client(&compiler(opts)).expect("newer binary wins");
    let file = write(dir, "src/p/Lib.java", LIB);
    fs::File::options()
        .write(true)
        .open(file)
        .expect("open")
        .set_modified(middle)
        .expect("timestamp");
    let long = assert_compiles_ok(&[("p/Lib.java", std::str::from_utf8(old).expect("source"))])
        .expect("classes");
    jar(&dir.join("bin.jar"), &[("p/Lib.class", &long["p.Lib"])]);
    let opts = CompilerOptions {
        class_path: vec![dir.join("bin.jar")],
        source_path: vec![dir.join("src")],
        ..options()
    };
    client(&compiler(opts)).expect("newer source wins");
}

#[test]
fn dos_zip_time_uses_local_zone_and_daylight_saving() {
    if openjdk_25_home().is_none() {
        return;
    }
    // Isolate TZ from other tests and the process-wide system time zone cache.
    if std::env::var_os("RISTRETTO_DRIVER_DOS_TIME_CHILD").is_none() {
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "driver_review::dos_zip_time_uses_local_zone_and_daylight_saving",
            ])
            .env("RISTRETTO_DRIVER_DOS_TIME_CHILD", "1")
            .env("TZ", "America/Denver")
            .output()
            .expect("child test");
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }

    let bytes = binary_lib().expect("library");
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let class = write(dir, "bin/p/Lib.class", bytes);
    let file = fs::File::options().write(true).open(class).expect("open");
    // Denver midnight on January 1 and July 1, 2001 is 07:00 and 06:00 UTC respectively.
    for (month, midnight) in [(1, 978_332_400u64), (7, 993_967_200)] {
        let date = zip::DateTime::from_date_and_time(2001, month, 1, 0, 0, 0).expect("DOS time");
        let archive = dir.join("src.jar");
        jar_at(&archive, &[("p/Lib.java", LIB.as_bytes())], date);
        let c = compiler(CompilerOptions {
            class_path: vec![dir.join("bin")],
            source_path: vec![archive],
            ..options()
        });
        for (seconds, use_source) in [(midnight - 2, true), (midnight + 2, false)] {
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
                .expect("binary timestamp");
            let output = client(&c).expect("compile");
            assert_eq!(
                output.classes.contains_key("p.Lib"),
                use_source,
                "month {month}, binary {seconds}"
            );
        }
    }
}

fn expanded_source_root(manifest: bool) {
    if shared_classpath().is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    jar(&dir.join("lib.jar"), &[("p/Lib.java", LIB.as_bytes())]);
    let path = if manifest {
        let path = dir.join("root.jar");
        jar(
            &path,
            &[(
                "META-INF/MANIFEST.MF",
                b"Manifest-Version: 1.0\r\nClass-Path: lib.jar\r\n\r\n",
            )],
        );
        path
    } else {
        dir.join("*")
    };
    let mut opts = CompilerOptions {
        class_path: vec![path],
        ..options()
    };
    assert!(
        client(&compiler(opts.clone()))
            .expect("implicit")
            .classes
            .contains_key("p.Lib")
    );
    opts.source_path_specified = true;
    source_error(client(&compiler(opts)));
}

#[test]
fn wildcard_classpath_discovers_sources() {
    expanded_source_root(false);
}
#[test]
fn manifest_classpath_discovers_sources() {
    expanded_source_root(true);
}

#[derive(Debug)]
struct Generator;
impl AnnotationProcessorHost for Generator {
    fn process_round(
        &self,
        units: &[CompilationUnit],
        _: &CompilerOptions,
    ) -> ristretto_compiler::Result<Vec<SourceUnit>> {
        if units[0].file_id == FileId(0) {
            Ok(vec![SourceUnit::new("Client.java", CLIENT)])
        } else {
            Ok(Vec::new())
        }
    }
}

#[test]
fn generated_source_discovers_implicit_dependencies() {
    if shared_classpath().is_none() {
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    write(temp.path(), "p/Lib.java", LIB);
    let opts = CompilerOptions {
        source_path: vec![temp.path().to_owned()],
        ..options()
    };
    let result = compiler(opts)
        .with_annotation_host(Arc::new(Generator))
        .compile_sources(&[SourceUnit::new("Start.java", "class Start {}")])
        .expect("generated");
    assert!(result.classes.contains_key("p.Lib"));
    assert!(result.classes.contains_key("Client"));
}

#[test]
fn adjacent_archive_collision_follows_reference_order() {
    if openjdk_25_home().is_none() {
        return;
    }
    if std::env::var_os("RISTRETTO_DRIVER_COLLISION_CHILD").is_some() {
        let opts = CompilerOptions {
            source_path: vec!["lib.jar".into()],
            source_files: vec!["Use.java".into()],
            threads: 4,
            ..options()
        };
        let c = compiler(opts);
        // javac 25 leaves the last referenced class in the working directory.
        for stream in [false, true] {
            for (fields, winner) in [
                ("r.X r; q.X q; p.X p;", "p/X"),
                ("p.X p; q.X q; r.X r;", "r/X"),
            ] {
                fs::write("Use.java", format!("class Use {{ {fields} }}")).expect("source");
                if stream {
                    c.compile_files_fast_exit().expect("stream");
                } else {
                    c.compile_files().expect("buffered");
                }
                let bytes = fs::read("X.class").expect("output");
                assert_eq!(
                    BinaryClassInfo::parse(&bytes, None)
                        .expect("class")
                        .internal_name,
                    winner
                );
            }
        }
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    jar(
        &temp.path().join("lib.jar"),
        &[
            ("p/X.java", b"package p; public class X {}"),
            ("q/X.java", b"package q; public class X {}"),
            ("r/X.java", b"package r; public class X {}"),
        ],
    );
    let output = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "driver_review::adjacent_archive_collision_follows_reference_order",
        ])
        .env("RISTRETTO_DRIVER_COLLISION_CHILD", "1")
        .current_dir(temp.path())
        .output()
        .expect("run");
    assert!(output.status.success(), "{output:?}");
    assert!(temp.path().join("X.class").exists());
}

// Round 2, driver and analysis.
mod round2 {
    use super::*;
    use ristretto_compiler::MemoryFileSystem;

    const ITEM: &str = "public class Item { public int get(){return 1;} }";
    const DIRECT: &str = "class Client { int f(){return Factory.item().get();} }";
    const SUB: &str = "class Client { int f(){return new Sub().get();} }";
    const GENERIC: &str =
        "class Client { int f(){for(var v:Bucket.items()) return v.get(); return 0;} }";

    fn binaries(dir: &Path, keep_item: bool) -> Option<CompilerOptions> {
        let classes = assert_compiles_ok(&[
            ("Item.java", ITEM),
            (
                "Factory.java",
                "public class Factory { public static Item item(){return null;} }",
            ),
            ("Sub.java", "public class Sub extends Item {}"),
            (
                "Bucket.java",
                "public class Bucket { public static java.util.List<Item> items(){return null;} }",
            ),
        ])?;
        for (name, bytes) in classes {
            if name != "Item" || keep_item {
                write(dir, &format!("bin/{name}.class"), bytes);
            }
        }
        Some(CompilerOptions {
            class_path: vec![dir.join("bin")],
            source_path: vec![dir.join("src")],
            ..options()
        })
    }

    fn check_preference(prefer_source: bool) {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(mut opts) = binaries(t.path(), true) else {
            return;
        };
        opts.prefer_source = prefer_source;
        let src = write(t.path(), "src/Item.java", ITEM.replace("int", "long"));
        let binary = t.path().join("bin/Item.class");
        let mtime = binary.metadata().expect("class").modified().expect("time");
        let file = fs::File::options().write(true).open(src).expect("source");
        let delta = std::time::Duration::from_secs(60);
        file.set_modified(if prefer_source {
            mtime - delta
        } else {
            mtime + delta
        })
        .expect("mtime");
        let result = compiler(opts).compile_sources(&[SourceUnit::new("Client.java", DIRECT)]);
        assert!(source_error(result).contains("long cannot be converted to int"));
    }

    #[test]
    fn prefer_source_for_binary_return() {
        check_preference(true);
    }
    #[test]
    fn prefer_newer_for_binary_return() {
        check_preference(false);
    }

    fn discover(client: &str) {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(opts) = binaries(t.path(), false) else {
            return;
        };
        write(t.path(), "src/Item.java", ITEM);
        let out = compiler(opts)
            .compile_sources(&[SourceUnit::new("Client.java", client)])
            .expect("discover Item");
        assert!(out.classes.contains_key("Item"));
    }
    #[test]
    fn binary_superclass_source() {
        discover(SUB);
    }
    #[test]
    fn binary_type_argument_source() {
        discover(GENERIC);
    }

    fn invalidate(client: &str) {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(opts) = binaries(t.path(), false) else {
            return;
        };
        let mut ws = Workspace::with_classpath(opts.clone(), compiler(opts).classpath().clone());
        change_return_type(&mut ws, client);
    }
    #[test]
    fn binary_superclass_edit() {
        invalidate(SUB);
    }
    #[test]
    fn binary_type_argument_edit() {
        invalidate(GENERIC);
    }

    #[test]
    fn missing_binary_return() {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(opts) = binaries(t.path(), false) else {
            return;
        };
        let result = compiler(opts).compile_sources(&[SourceUnit::new(
            "Client.java",
            "class Client {Object f(){return Factory.item();}}",
        )]);
        assert!(source_error(result).contains("cannot access Item"));
    }

    #[test]
    fn empty_record_metadata() {
        let Some(classes) = assert_compiles_ok(&[("Marker.java", "public record Marker() {}")])
        else {
            return;
        };
        assert!(
            BinaryClassInfo::parse(&classes["Marker"], None)
                .expect("parse")
                .is_record()
        );
    }

    #[test]
    fn empty_record_pattern() {
        let Some(classes) = assert_compiles_ok(&[("Marker.java", "public record Marker() {}")])
        else {
            return;
        };
        let t = tempfile::tempdir().expect("tempdir");
        write(t.path(), "Marker.class", &classes["Marker"]);
        compiler(CompilerOptions {
            class_path: vec![t.path().into()],
            ..options()
        })
        .compile_sources(&[SourceUnit::new(
            "Use.java",
            "class Use { boolean test(Object x){return x instanceof Marker();} }",
        )])
        .expect("binary record");
    }

    const APP: &str = "module app {requires lib;}";
    const USE: &str = "package usepkg; import p.Lib; class Use { Lib val; }";
    const IMPORT: &str = "package usepkg; import module lib; class Use { Lib val; }";

    fn module_bin(dir: &Path, name: &str, targets: &str) -> Option<PathBuf> {
        let descriptor = format!("module {name} {{exports p{targets};}}");
        let classes =
            assert_compiles_ok(&[("module-info.java", &descriptor), ("p/Lib.java", LIB)])?;
        let root = dir.join("mods").join(name);
        write(&root, "module-info.class", &classes["module-info"]);
        write(&root, "p/Lib.class", &classes["p.Lib"]);
        Some(root)
    }

    fn app(
        opts: CompilerOptions,
        source: &str,
    ) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
        compiler(opts).compile_sources(&[
            SourceUnit::new("module-info.java", APP),
            SourceUnit::new("usepkg/Use.java", source),
        ])
    }

    #[test]
    fn requires_precedes_class_path() {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(lib) = module_bin(t.path(), "lib", "") else {
            return;
        };
        write(
            t.path(),
            "cp/p/Lib.class",
            fs::read(lib.join("p/Lib.class")).expect("class"),
        );
        app(
            CompilerOptions {
                module_path: vec![lib],
                class_path: vec![t.path().join("cp")],
                ..options()
            },
            USE,
        )
        .expect("named module");
    }

    fn source_modules(dir: &Path, source: &str) -> CompilerOptions {
        write(dir, "src/lib/module-info.java", "module lib { exports p; }");
        write(dir, "src/lib/p/Lib.java", LIB);
        write(dir, "src/app/module-info.java", APP);
        CompilerOptions {
            source_files: vec![write(dir, "src/app/usepkg/Use.java", source)],
            module_source_path: vec![dir.join("src")],
            output_dir: Some(dir.join("out")),
            ..options()
        }
    }

    #[test]
    fn add_source_module() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("tempdir");
        let mut opts = source_modules(t.path(), USE);
        opts.add_modules.push("lib".into());
        compiler(opts).compile_files().expect("source module");
    }

    #[test]
    fn mapped_module_path() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("tempdir");
        let dir = t.path();
        write(dir, "tree/module-info.java", "module lib { exports p; }");
        let input = write(dir, "tree/p/Lib.java", LIB);
        let mapping = format!("lib={}", dir.join("tree").display());
        let opts = CompilerOptions::parse_javac_args(&[
            "--module-source-path",
            &mapping,
            "-d",
            &dir.join("out").to_string_lossy(),
            &input.to_string_lossy(),
        ])
        .expect("options");
        compiler(opts).compile_files().expect("mapped module");
        assert!(dir.join("out/lib/p/Lib.class").is_file());
    }

    #[test]
    fn reuse_module_output() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("tempdir");
        let dir = t.path();
        let mut opts = source_modules(dir, USE);
        opts.source_files = vec![dir.join("src/lib/p/Lib.java")];
        compiler(opts.clone()).compile_files().expect("first");
        write(dir, "next/lib/module-info.java", "module lib {exports p;}");
        opts.module_source_path = vec![dir.join("next")];
        opts.source_files = vec![write(
            dir,
            "next/lib/p/More.java",
            "package p; class More { Lib l; }",
        )];
        compiler(opts).compile_files_fast_exit().expect("reuse");
        assert!(dir.join("out/lib/p/More.class").is_file());
    }

    #[test]
    fn source_module_import() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("tempdir");
        compiler(source_modules(t.path(), IMPORT))
            .compile_files()
            .expect("implicit module import");
        assert!(t.path().join("out/lib/p/Lib.class").exists());
    }

    #[test]
    fn qualified_binary_module_import() {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(lib) = module_bin(t.path(), "lib", " to app") else {
            return;
        };
        app(
            CompilerOptions {
                module_path: vec![lib],
                ..options()
            },
            IMPORT,
        )
        .expect("qualified export");
    }

    #[test]
    fn unreadable_module_import() {
        if shared_classpath().is_none() {
            return;
        }
        let r = compiler(options()).compile_sources(&[
            SourceUnit::new("module-info.java", "module app {}"),
            SourceUnit::new(
                "usepkg/Use.java",
                "package usepkg; import module java.sql; class Use {}",
            ),
        ]);
        assert!(source_error(r).contains("does not read"));
    }

    #[test]
    fn unnamed_split_package() {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(lib) = module_bin(t.path(), "lib", "") else {
            return;
        };
        let other = module_bin(t.path(), "other", "").expect("other");
        let opts = CompilerOptions {
            module_path: vec![lib, other],
            add_modules: vec!["lib".into(), "other".into()],
            ..options()
        };
        let r = compiler(opts).compile_sources(&[SourceUnit::new("B.java", "class B {}")]);
        assert!(source_error(r).contains("reads package p"));
    }

    #[test]
    fn missing_transitive_requires() {
        let t = tempfile::tempdir().expect("tempdir");
        let Some(lib) = module_bin(t.path(), "lib", "") else {
            return;
        };
        let bridge = compiler(CompilerOptions {
            module_path: vec![lib],
            ..options()
        })
        .compile_sources(&[SourceUnit::new(
            "module-info.java",
            "module bridge {requires transitive lib;}",
        )])
        .expect("bridge");
        write(
            t.path(),
            "bridge/module-info.class",
            &bridge.classes["module-info"],
        );
        let r = compiler(CompilerOptions {
            module_path: vec![t.path().join("bridge")],
            ..options()
        })
        .compile_sources(&[SourceUnit::new(
            "module-info.java",
            "module app {requires bridge;}",
        )]);
        assert!(source_error(r).contains("module not found: lib"));
    }

    #[test]
    fn automatic_name() {
        let Some(bytes) = binary_lib() else { return };
        let t = tempfile::tempdir().expect("tempdir");
        let path = t.path().join("foo_bar-2.1.jar");
        jar(&path, &[("p/Lib.class", &bytes)]);
        let opts = CompilerOptions {
            module_path: vec![path],
            add_modules: vec!["foo.bar".into()],
            ..options()
        };
        client(&compiler(opts)).expect("automatic name");
    }

    #[test]
    fn numeric_automatic_name_preserves_full_stem() {
        let Some(bytes) = binary_lib() else { return };
        let t = tempfile::tempdir().expect("tempdir");
        let path = t.path().join("123-456.jar");
        jar(&path, &[("p/Lib.class", &bytes)]);
        let opts = CompilerOptions {
            module_path: vec![path],
            add_modules: vec!["123.456".into()],
            ..options()
        };
        client(&compiler(opts)).expect("numeric automatic name");
    }

    #[test]
    fn wildcard_source_archive() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("tempdir");
        let path = t.path().join("source.jar");
        jar(&path, &[("p/Lib.java", LIB.as_bytes())]);
        let out = compiler(CompilerOptions {
            source_path: vec![path],
            ..options()
        })
        .compile_sources(&[SourceUnit::new("B.java", "import p.*; class B {}")])
        .expect("package");
        assert!(!out.classes.contains_key("p.Lib"));
    }

    #[test]
    fn wildcard_requires_package() {
        if shared_classpath().is_none() {
            return;
        }
        assert!(
            source_error(
                compiler(options())
                    .compile_sources(&[SourceUnit::new("B.java", "import java.*; class B {}")])
            )
            .contains("does not exist")
        );
    }

    fn invalid_options(args: &[&str]) {
        let Some(jdk) = openjdk_25_home() else { return };
        let opts = CompilerOptions {
            java_home: Some(jdk.clone()),
            ..options()
        };
        let result =
            CompilerOptions::parse_javac_args_with_defaults(opts, args).and_then(Compiler::new);
        assert!(matches!(result, Err(Error::InvalidOption(_))), "{result:?}");
    }
    #[test]
    fn release_with_system_export() {
        invalid_options(&[
            "--release",
            "17",
            "--add-exports",
            "java.base/java.lang=ALL-UNNAMED",
        ]);
    }
    #[test]
    fn conflicting_source_paths() {
        invalid_options(&["--source-path", "other", "--module-source-path", "mods"]);
    }
    #[test]
    fn legacy_release_with_module_path() {
        invalid_options(&["--release", "8", "--module-path", "mods"]);
    }

    #[test]
    fn in_memory_module_outputs() {
        if shared_classpath().is_none() {
            return;
        }
        let output = compiler(options())
            .compile_sources(&[
                SourceUnit::new("x/module-info.java", "module x {}"),
                SourceUnit::new("y/module-info.java", "module y {}"),
            ])
            .expect("multi-module API");
        for name in ["x", "y"] {
            let bytes = &output.classes[&format!("{name}/module-info")];
            assert_eq!(
                BinaryClassInfo::parse(bytes, None)
                    .expect("binary")
                    .module
                    .expect("module")
                    .name,
                name
            );
        }
    }

    #[test]
    fn workspace_encoding() {
        let Some(jdk) = openjdk_25_home() else { return };
        let vfs = Arc::new(MemoryFileSystem::new());
        vfs.set_bytes(
            "Latin.java",
            b"class Latin { String s=\"caf\xe9\"; }".to_vec(),
        );
        let mut ws = Workspace::new(
            CompilerOptions {
                java_home: Some(jdk.clone()),
                encoding: "ISO-8859-1".into(),
                ..options()
            },
            vfs,
        )
        .expect("workspace");
        ws.load_file("Latin.java").expect("latin1");
        let a = ws.analysis();
        let file = a.file_id(Path::new("Latin.java")).expect("id");
        assert!(a.file(file).expect("file").text.contains("café"));
        assert_eq!(a.all_diagnostics(), []);
    }

    fn navigate(text: &str, decl: &str, usage: &str) {
        let Some(cp) = shared_classpath() else { return };
        let mut ws = Workspace::with_classpath(options(), cp);
        ws.set_file("A.java", text);
        let a = ws.analysis();
        assert!(a.all_diagnostics().is_empty(), "{:?}", a.all_diagnostics());
        let id = a.file_id(Path::new("A.java")).expect("id");
        let d = u32::try_from(text.find(decl).expect("declaration")).expect("offset");
        let u = u32::try_from(text.find(usage).expect("use")).expect("offset");
        assert_eq!(a.definition_at(id, u).expect("definition").range.start, d);
        assert_eq!(a.type_at(id, u).expect("type").to_string(), "int");
        assert!(a.references(id, d).iter().any(|s| s.range.contains(u)));
    }

    #[test]
    fn constructor_arguments() {
        navigate(
            "class A { A(int x){ this(x, 0); } A(int a,int b){} }",
            "x)",
            "x,",
        );
    }
    #[test]
    fn enum_arguments() {
        navigate(
            "enum E { ONE(E.K); static final int K=1; E(int n){} }",
            "K=",
            "K)",
        );
    }
}

// Regression cases for the third cumulative review.
mod round3 {
    use super::*;
    use ristretto_compiler::{
        ClassPathIndex, MemoryFileSystem, NativeFileSystem, OverlayFileSystem, SourceVersion,
    };

    fn compile(
        c: &Compiler,
        text: &str,
    ) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
        c.compile_sources(&[SourceUnit::new("Use.java", text)])
    }

    fn sources(dir: &Path) -> CompilerOptions {
        CompilerOptions {
            source_path: vec![dir.join("src")],
            ..options()
        }
    }

    #[test]
    fn repeated_output_refreshes_symbols() {
        let Some(bytes) = binary_lib() else { return };
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(d, "out/p/Lib.class", bytes);
        let c = compiler(CompilerOptions {
            class_path: vec![d.join("out")],
            output_dir: Some(d.join("out")),
            ..options()
        });
        let app = write(d, "src/Client.java", CLIENT);
        c.compile_paths(std::slice::from_ref(&app))
            .expect("fixture");
        let lib = write(d, "src/p/Lib.java", LIB.replace("int", "long"));
        c.compile_paths(&[lib]).expect("fixture");
        assert!(source_error(c.compile_paths(&[app])).contains("long cannot be converted"));
    }

    #[test]
    fn repeated_output_refreshes_listing() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        fs::create_dir_all(d.join("out")).expect("fixture");
        let c = compiler(CompilerOptions {
            class_path: vec![d.join("out")],
            output_dir: Some(d.join("out")),
            ..options()
        });
        c.compile_paths(&[write(d, "src/p/Lib.java", LIB)])
            .expect("fixture");
        client(&c).expect("fixture");
    }

    #[test]
    fn repeated_output_creates_classpath_root() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let c = compiler(CompilerOptions {
            class_path: vec![d.join("out")],
            output_dir: Some(d.join("out")),
            ..options()
        });
        c.compile_paths(&[write(d, "src/p/Lib.java", LIB)])
            .expect("fixture");
        client(&c).expect("fixture");
    }

    const BASE: &str = "package p; public class Base { public int f(){return 1;} }";
    const EX: &str = "package p; public class E extends Exception {}";
    const INHERITED: &str = "class Use extends p.Lib { int x=f(); }";
    const THROWS: &str = "class Use {void f(){p.Lib.run();}}";

    fn binary_api(d: &Path) -> Option<CompilerOptions> {
        let classes = assert_compiles_ok(&[
            ("p/Base.java", BASE),
            ("p/E.java", EX),
            ("p/X.java", "package p; public class X {}"),
            (
                "p/Lib.java",
                "package p; public class Lib extends Base {public static void run() throws E {} public static java.util.List<X> get(){return null;} public static void take(X x){} }",
            ),
        ])?;
        write(d, "cp/p/Lib.class", &classes["p.Lib"]);
        write(d, "src/p/Base.java", BASE);
        write(d, "src/p/E.java", EX);
        Some(CompilerOptions {
            class_path: vec![d.join("cp")],
            ..sources(d)
        })
    }
    #[test]
    fn binary_header_dependency() {
        let t = tempfile::tempdir().expect("fixture");
        let Some(o) = binary_api(t.path()) else {
            return;
        };
        let out = compile(&compiler(o), "class Use extends p.Lib {}").expect("fixture");
        assert!(out.classes.contains_key("p.Base"));
    }
    #[test]
    fn binary_inherited_call() {
        let t = tempfile::tempdir().expect("fixture");
        let Some(o) = binary_api(t.path()) else {
            return;
        };
        let c = compiler(o);
        compile(&c, INHERITED).expect("fixture");
        compile(&c, "class Use {int g(p.Lib x){return x.f();}}").expect("fixture");
    }
    #[test]
    fn binary_throws() {
        let t = tempfile::tempdir().expect("fixture");
        let Some(o) = binary_api(t.path()) else {
            return;
        };
        assert!(source_error(compile(&compiler(o), THROWS)).contains("unreported exception"));
    }

    fn edit_binary_dependency(file: &str, old: &str, new: &str, usage: &str, expected: &str) {
        let t = tempfile::tempdir().expect("fixture");
        let Some(o) = binary_api(t.path()) else {
            return;
        };
        let mut ws = Workspace::with_classpath(o.clone(), compiler(o).classpath().clone());
        ws.set_file(file, old);
        ws.set_file("Use.java", usage);
        let before = ws.analysis();
        assert_eq!(before.all_diagnostics(), []);
        ws.set_file(file, new);
        let a = ws.analysis();
        assert!(
            a.diagnostics(FileId(1))
                .iter()
                .any(|d| d.message.contains(expected)),
            "{:?}",
            a.all_diagnostics()
        );
        assert_eq!(before.all_diagnostics(), []);
    }
    #[test]
    fn binary_header_edit() {
        edit_binary_dependency(
            "p/Base.java",
            BASE,
            &BASE.replace("int", "long"),
            INHERITED,
            "long cannot be converted",
        );
    }
    #[test]
    fn binary_throws_edit() {
        edit_binary_dependency(
            "p/E.java",
            &EX.replace("Exception", "RuntimeException"),
            EX,
            THROWS,
            "unreported exception",
        );
    }
    fn missing_type(usage: &str) {
        let t = tempfile::tempdir().expect("fixture");
        let Some(o) = binary_api(t.path()) else {
            return;
        };
        let c = compiler(o);
        assert!(source_error(compile(&c, usage)).contains("cannot access p.X"));
        write(t.path(), "src/p/X.java", "package p; public class X {}");
        compile(&c, usage).expect("fixture");
    }
    #[test]
    fn missing_generic_result() {
        missing_type("class Use { Object o=p.Lib.get().get(0); }");
    }
    #[test]
    fn missing_method_parameter() {
        missing_type("class Use {void f(){p.Lib.take(null);}}");
    }

    fn module(dir: &Path, pkg: &str) -> Option<PathBuf> {
        let path = dir.join(pkg);
        let classes = assert_compiles_ok(&[
            (
                "module-info.java",
                &format!("module lib {{exports {pkg};}}"),
            ),
            (
                "Lib.java",
                &LIB.replace("package p", &format!("package {pkg}")),
            ),
        ])?;
        write(&path, "module-info.class", &classes["module-info"]);
        write(
            &path,
            &format!("{pkg}/Lib.class"),
            &classes[&format!("{pkg}.Lib")],
        );
        Some(path)
    }
    #[test]
    fn module_package_hides_classpath() {
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let Some(path) = module(d, "p") else { return };
        let other =
            assert_compiles_ok(&[("p/A.java", "package p; public class A {}")]).expect("fixture");
        write(d, "cp/p/A.class", &other["p.A"]);
        let mut o = CompilerOptions {
            class_path: vec![d.join("cp")],
            module_path: vec![path],
            ..options()
        };
        let use_a = "class Use { Object a=new p.A(); }";
        compile(&compiler(o.clone()), use_a).expect("fixture");
        o.add_modules.push("lib".into());
        source_error(compile(&compiler(o), use_a));
    }
    #[test]
    fn first_module_wins() {
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let Some(first) = module(d, "p") else { return };
        let second = module(d, "q").expect("fixture");
        let c = compiler(CompilerOptions {
            module_path: vec![first, second],
            add_modules: vec!["lib".into()],
            ..options()
        });
        client(&c).expect("fixture");
        source_error(compile(&c, "class Use {q.Lib x;}"));
        assert!(!c.classpath().has_class("q/Lib"));
    }
    #[test]
    fn unresolved_module_source() {
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let Some(path) = module(d, "p") else { return };
        let src = write(d, "src/p/Lib.java", LIB);
        fs::File::options()
            .write(true)
            .open(src)
            .expect("fixture")
            .set_modified(std::time::UNIX_EPOCH)
            .expect("fixture");
        let c = compiler(CompilerOptions {
            module_path: vec![path],
            ..sources(d)
        });
        assert!(client(&c).expect("fixture").classes.contains_key("p.Lib"));
    }
    #[test]
    fn malformed_descriptor() {
        let Some(bytes) = binary_lib() else { return };
        let t = tempfile::tempdir().expect("fixture");
        let path = t.path().join("lib.jar");
        jar(
            &path,
            &[("module-info.class", b"broken"), ("p/Lib.class", &bytes)],
        );
        let o = CompilerOptions {
            module_path: vec![path],
            add_modules: vec!["lib".into()],
            ..options()
        };
        assert!(
            shared_classpath()
                .expect("fixture")
                .with_user_classpath(&o)
                .is_err()
        );
    }
    #[test]
    fn automatic_module_reads_peers() {
        let Some(bytes) = binary_lib() else { return };
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let other =
            assert_compiles_ok(&[("q/B.java", "package q; public class B {}")]).expect("fixture");
        jar(&d.join("one.jar"), &[("p/Lib.class", &bytes)]);
        jar(&d.join("two.jar"), &[("q/B.class", &other["q.B"])]);
        let c = compiler(CompilerOptions {
            module_path: vec![d.to_owned()],
            ..options()
        });
        c.compile_sources(&[
            SourceUnit::new("module-info.java", "module client {requires one;}"),
            SourceUnit::new("r/Use.java", "package r; class Use { q.B b; }"),
        ])
        .expect("fixture");
    }

    #[test]
    fn single_module_output() {
        check_single_module_output(false);
    }
    #[test]
    fn reused_single_module_output() {
        check_single_module_output(true);
    }
    fn check_single_module_output(reuse: bool) {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let desc = write(d, "s/module-info.java", "module lib {exports p;}");
        let o = CompilerOptions {
            output_dir: Some(d.join("out")),
            ..options()
        };
        let c = compiler(o.clone());
        c.compile_paths(&[desc.clone(), write(d, "s/p/Lib.java", LIB)])
            .expect("fixture");
        let c = if reuse { c } else { compiler(o) };
        c.compile_paths(&[
            desc,
            write(d, "s/p/More.java", "package p; class More {Lib x;}"),
        ])
        .expect("fixture");
    }
    #[test]
    fn multi_release_index() {
        let Some(bytes) = binary_lib() else { return };
        let t = tempfile::tempdir().expect("fixture");
        let other =
            assert_compiles_ok(&[("p/Lib.java", &LIB.replace("int", "long"))]).expect("fixture");
        let path = t.path().join("lib.jar");
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n",
                ),
                ("p/Lib.class", &other["p.Lib"]),
                ("META-INF/versions/17/p/Lib.class", &bytes),
            ],
        );
        let o = CompilerOptions {
            java_home: openjdk_25_home().cloned(),
            release: Some(SourceVersion::Java11),
            class_path: vec![path],
            ..options()
        };
        let cp = ClassPathIndex::from_options(&o).expect("fixture");
        assert!(
            source_error(client(&Compiler::with_classpath(o, Arc::new(cp))))
                .contains("long cannot be converted")
        );
    }
    #[test]
    fn multi_release_sources() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let path = t.path().join("src.jar");
        jar(
            &path,
            &[
                (
                    "META-INF/MANIFEST.MF",
                    b"Manifest-Version: 1.0\r\nMulti-Release: true\r\n\r\n",
                ),
                ("p/Lib.java", b"package p; public class Lib {}"),
                ("META-INF/versions/17/p/Lib.java", LIB.as_bytes()),
            ],
        );
        let mut o = CompilerOptions {
            source_path: vec![path],
            ..options()
        };
        client(&compiler(o.clone())).expect("fixture");
        o.target_version = SourceVersion::Java11.default_target();
        o.source_version = SourceVersion::Java11;
        source_error(client(&compiler(o)));
    }
    #[test]
    fn inherited_shadows_wildcard_source() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(
            d,
            "src/p/Base.java",
            "package p; public class Base extends Middle {}",
        );
        write(
            d,
            "src/p/Middle.java",
            "package p; class Middle { public static class Config {} }",
        );
        write(
            d,
            "src/q/Config.java",
            "package q; public class Config { int x=true; }",
        );
        let out = compile(
            &compiler(sources(d)),
            "import q.*; class Use extends p.Base { Config c; }",
        )
        .expect("fixture");
        assert!(!out.classes.contains_key("q.Config"));
    }

    #[test]
    fn inherited_shadows_source() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(d, "src/Base.java", "class Base {static class Config {}}");
        let c = compiler(sources(d));
        for text in ["class Config {int x=true;}", "class Config {}"] {
            write(d, "src/Config.java", text);
            let out = compile(&c, "class Use extends Base { Config c; }").expect("fixture");
            assert!(!out.classes.contains_key("Config"));
        }
        assert!(
            compile(
                &c,
                "class Use extends Base {Config c;} class Other {Config d;}"
            )
            .expect("fixture")
            .classes
            .contains_key("Config")
        );
    }
    #[test]
    fn varargs_annotation() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        write(
            t.path(),
            "src/p/Anno.java",
            "package p; import java.lang.annotation.*; @Target(ElementType.TYPE_USE) public @interface Anno {}",
        );
        for member in ["void f", "Use"] {
            let out = compile(
                &compiler(sources(t.path())),
                &format!("class Use {{ {member}(String @p.Anno ... a){{}} }}"),
            )
            .expect("fixture");
            assert!(out.classes.contains_key("p.Anno"));
        }
    }
    fn service(
        decl: &str,
        ty: &str,
    ) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
        compiler(options()).compile_sources(&[
            SourceUnit::new("module-info.java", format!("module lib {{ {decl} }}")),
            SourceUnit::new("p/S.java", format!("package p; public {ty}")),
        ])
    }
    const PROVIDES: &str = "provides java.lang.Runnable with p.S;";
    #[test]
    fn invalid_factory() {
        if shared_classpath().is_none() {
            return;
        }
        source_error(service(
            PROVIDES,
            "class S implements Runnable {public void run(){} public static String provider(){return null;}}",
        ));
    }
    #[test]
    fn enum_provider() {
        if shared_classpath().is_none() {
            return;
        }
        service(PROVIDES,"enum S implements Runnable {X; public void run(){} public static Runnable provider(){return X;}}").expect("fixture");
    }
    #[test]
    fn enum_service() {
        if shared_classpath().is_none() {
            return;
        }
        source_error(service("uses p.S;", "enum S {X}"));
    }
    #[test]
    fn opens_package() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(d, "src/module-info.java", "module m {opens p;}");
        let src = write(d, "src/q/Use.java", "package q; class Use {}");
        let o = CompilerOptions {
            output_dir: Some(d.join("out")),
            source_files: vec![src],
            ..sources(d)
        };
        let absent = compiler(o.clone()).compile_files().expect("fixture");
        assert!(absent.rendered_diagnostics.contains("package is empty"));
        write(d, "src/p/Other.java", "package p; public class Other {}");
        let present = compiler(o).compile_files().expect("fixture");
        assert_eq!(
            present.diagnostics.len(),
            0,
            "{}",
            present.rendered_diagnostics
        );
    }
    #[test]
    fn transitive_java_base() {
        let Some(cp) = shared_classpath() else { return };
        let inputs = [SourceUnit::new(
            "module-info.java",
            "module lib {requires transitive java.base;}",
        )];
        compiler(options())
            .compile_sources(&inputs)
            .expect("fixture");
        let c = Compiler::with_classpath(
            CompilerOptions {
                source_version: SourceVersion::Java17,
                ..options()
            },
            cp,
        );
        assert!(source_error(c.compile_sources(&inputs)).contains("java.base"));
    }
    #[test]
    fn wildcard_module_root() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(
            d,
            "src/m/main/java/module-info.java",
            "module m {exports p;}",
        );
        write(d, "src/m/main/java/p/Lib.java", LIB);
        let src = write(
            d,
            "src/m/main/java/p/Use.java",
            "package p; class Use {Lib x;}",
        );
        compiler(CompilerOptions {
            module_source_path: vec![d.join("src/*/main/java")],
            output_dir: Some(d.join("out")),
            ..options()
        })
        .compile_paths(&[src])
        .expect("fixture");
        assert!(d.join("out/m/p/Lib.class").exists());
    }
    #[test]
    fn outside_source_path() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(d, "src/module-info.java", "module m {}");
        let src = write(d, "Use.java", "package x; class Use {}");
        source_error(
            compiler(CompilerOptions {
                output_dir: Some(d.join("out")),
                ..sources(d)
            })
            .compile_paths(&[src]),
        );
    }
    #[test]
    fn missing_module_output() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(d, "src/m/module-info.java", "module m {}");
        let src = write(d, "src/m/p/Lib.java", LIB);
        let c = compiler(CompilerOptions {
            module_source_path: vec![d.join("src")],
            source_files: vec![src],
            ..options()
        });
        assert!(matches!(
            c.compile_files_fast_exit(),
            Err(Error::InvalidOption(_))
        ));
        assert!(matches!(c.compile_files(), Err(Error::InvalidOption(_))));
        assert!(!d.join("src/m/p/Lib.class").exists());
    }
    #[test]
    fn adjacent_order() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let paths = (0..8)
            .rev()
            .map(|i| {
                write(
                    d,
                    &format!("Use{i}.java"),
                    format!("package p{i}; class A {{int foo{i}(){{return {i};}}}}"),
                )
            })
            .collect();
        let c = compiler(CompilerOptions {
            threads: 4,
            source_files: paths,
            ..options()
        });
        for fast in [false, true, true, true] {
            if fast {
                c.compile_files_fast_exit().expect("fixture");
            } else {
                c.compile_files().expect("fixture");
            }
            let bytes = fs::read(d.join("A.class")).expect("fixture");
            assert_eq!(
                BinaryClassInfo::parse(&bytes, None)
                    .expect("fixture")
                    .internal_name,
                "p0/A"
            );
        }
    }
    #[test]
    fn relative_duplicate_inputs() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let args = write(t.path(), "args", "A.java ./A.java");
        let o = CompilerOptions::parse_javac_args_with_defaults(
            CompilerOptions {
                output_dir: Some(t.path().join("out")),
                ..options()
            },
            &[format!("@{}", args.display()), "A.java".to_owned()],
        )
        .expect("fixture");
        let vfs = MemoryFileSystem::new();
        vfs.set_text("A.java", "class A {}");
        let c = compiler(o).with_vfs(Arc::new(vfs));
        assert_eq!(c.compile_files().expect("fixture").classes.len(), 1);
        c.compile_paths(&[PathBuf::from("A.java"), PathBuf::from("./A.java")])
            .expect("fixture");
    }

    #[test]
    fn duplicate_inputs() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        let src = write(d, "A.java", "class A {}");
        let args = write(
            d,
            "args",
            format!(
                "\"{}\"\n\"{}\"",
                src.to_string_lossy().replace('\\', "/"),
                d.join("./A.java").to_string_lossy().replace('\\', "/")
            ),
        );
        let o = CompilerOptions::parse_javac_args_with_defaults(
            CompilerOptions {
                output_dir: Some(d.join("out")),
                ..options()
            },
            &[format!("@{}", args.display()), src.display().to_string()],
        )
        .expect("fixture");
        let c = compiler(o);
        assert_eq!(c.compile_files().expect("fixture").classes.len(), 1);
        c.compile_files_fast_exit().expect("fixture");
        c.compile_paths(&[src.clone(), src]).expect("fixture");
    }
    #[test]
    fn captured_for_constant() {
        let Some(cp) = shared_classpath() else { return };
        let mut ws = Workspace::with_classpath(options(), cp.clone());
        for n in [127, 128, 127] {
            let text = format!(
                "class C {{void m(){{for(final int i={n};;) {{ class L {{final int V=i; byte b=V;}} break;}}}}}}"
            );
            let mut fresh = Workspace::with_classpath(options(), cp.clone());
            fresh.set_file("C.java", text.clone());
            ws.set_file("C.java", text);
            let expected = fresh.analysis().all_diagnostics().len();
            assert_eq!(expected, usize::from(n == 128));
            assert_eq!(ws.analysis().all_diagnostics().len(), expected);
        }
    }
    #[test]
    fn captured_constant() {
        let Some(cp) = shared_classpath() else { return };
        let mut ws = Workspace::with_classpath(options(), cp);
        for n in [127, 128, 127] {
            ws.set_file(
                "C.java",
                format!(
                    "class C {{void m(){{final int i={n}; class L {{final int V=i; byte b=V;}}}}}}"
                ),
            );
            assert_eq!(ws.analysis().all_diagnostics().len(), usize::from(n == 128));
        }
    }
    #[test]
    fn deep_queries() {
        let Some(cp) = shared_classpath() else { return };
        if std::env::var_os("RISTRETTO_DEEP_QUERY_CHILD").is_none() {
            let result = Command::new(std::env::current_exe().expect("fixture"))
                .args(["--exact", "driver_review::round3::deep_queries"])
                .env("RISTRETTO_DEEP_QUERY_CHILD", "1")
                .output()
                .expect("fixture");
            assert!(result.status.success(), "{result:?}");
            assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
            return;
        }
        let mut ws = Workspace::with_classpath(options(), cp);
        ws.set_file(
            "C.java",
            format!("class C {{int m(int x){{return x{};}}}}", "+x".repeat(4000)),
        );
        let a = ws.analysis();
        assert_eq!(a.all_diagnostics(), []);
        assert!(a.semantic_tokens(FileId(0)).len() > 4000);
        assert!(a.type_at(FileId(0), 30).is_some());
    }
    #[test]
    fn overlay_dot_root() {
        if shared_classpath().is_none() {
            return;
        }
        let t = tempfile::tempdir().expect("fixture");
        let d = t.path();
        write(d, "Lib.java", "class Lib {static long value(){return 0;}}");
        let overlay = MemoryFileSystem::new();
        overlay.set_text(
            d.join("Lib.java"),
            "class Lib {static int value(){return 0;}}",
        );
        let c = compiler(CompilerOptions {
            source_path: vec![d.join(".")],
            ..options()
        })
        .with_vfs(Arc::new(OverlayFileSystem::new(
            overlay,
            Arc::new(NativeFileSystem),
        )));
        compile(&c, "class Use {int x=Lib.value();}").expect("fixture");
    }
}

// Cumulative round 4. Exercise both reusable library snapshots and on-disk javac builds.
mod round4 {
    use super::*;

    const F: &str = "package p; public interface F extends java.util.function.IntSupplier {}";
    const CALL: &str = "class Use {int x=p.Api.f(()->42);}";
    fn binary_overloads(d: &Path) -> Option<CompilerOptions> {
        let classes = assert_compiles_ok(&[
            ("p/F.java", F),
            (
                "p/Api.java",
                "package p; public class Api {public static int f(java.util.function.IntSupplier x){return 1;} public static int f(F x){return 2;} public static int g(F x){return 3;}}",
            ),
        ])?;
        write(d, "cp/p/Api.class", &classes["p.Api"]);
        Some(CompilerOptions {
            class_path: vec![d.join("cp")],
            source_path: vec![d.join("src")],
            ..options()
        })
    }
    fn compile(
        c: &Compiler,
        text: &str,
    ) -> ristretto_compiler::Result<ristretto_compiler::CompileOutput> {
        c.compile_sources(&[SourceUnit::new("Use.java", text)])
    }
    #[test]
    fn overload_dependency_before_selection() {
        let tmp = tempfile::tempdir().expect("dir");
        let Some(opts) = binary_overloads(tmp.path()) else {
            return;
        };
        write(tmp.path(), "src/p/F.java", F);
        let result = compile(&compiler(opts), CALL).expect("compile");
        let descriptor = b"(Lp/F;)I";
        assert!(
            result.classes["Use"]
                .windows(descriptor.len())
                .any(|w| w == descriptor),
            "wrong overload, expected f(p.F)"
        );
        assert!(result.classes.contains_key("p.F"));
    }
    #[test]
    fn candidate_dependency_before_applicability() {
        let tmp = tempfile::tempdir().expect("dir");
        let Some(opts) = binary_overloads(tmp.path()) else {
            return;
        };
        write(tmp.path(), "src/p/F.java", F);
        compile(&compiler(opts), &CALL.replace(".f(", ".g(")).expect("resolve SAM");
    }
    #[test]
    fn overload_dependency_after_edit() {
        let tmp = tempfile::tempdir().expect("dir");
        let Some(opts) = binary_overloads(tmp.path()) else {
            return;
        };
        let mut ws = Workspace::with_classpath(opts.clone(), compiler(opts).classpath().clone());
        ws.set_file("Use.java", CALL);
        for (src, param) in [
            ("package p; public interface F {}", "IntSupplier"),
            (F, "p.F"),
            ("package p; public interface F {}", "IntSupplier"),
        ] {
            ws.set_file("p/F.java", src);
            let a = ws.analysis();
            assert_eq!(a.all_diagnostics(), []);
            let h = a
                .hover_at(
                    FileId(0),
                    u32::try_from(CALL.find("f(").expect("call")).expect("offset"),
                )
                .expect("method");
            assert!(h.label.contains(param), "expected {param}, got {h:?}");
        }
    }

    fn modules(d: &Path) -> CompilerOptions {
        CompilerOptions {
            module_source_path: vec![d.join("s")],
            output_dir: Some(d.join("out")),
            ..options()
        }
    }
    #[test]
    fn partial_rebuild_preserves_module_packages() {
        let Some(home) = openjdk_25_home() else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "s/m/module-info.java", "module m {exports api;}");
        let main = write(
            d,
            "s/m/api/Main.java",
            "package api; public class Main {public static void main(String[] a){System.out.print(hidden.Helper.get());}}",
        );
        let helper = write(
            d,
            "s/m/hidden/Helper.java",
            "package hidden; public class Helper {public static int get(){return 42;}}",
        );
        compiler(modules(d))
            .compile_paths(&[main.clone(), helper])
            .expect("initial");
        compiler(modules(d))
            .compile_paths(&[main])
            .expect("incremental");
        assert!(d.join("out/m/hidden/Helper.class").is_file());
        let out = Command::new(ristretto_test_util::jdk::tool_path(home, "java"))
            .arg("-XX:-UsePerfData")
            .arg("-p")
            .arg(d.join("out"))
            .args(["-m", "m/api.Main"])
            .output()
            .expect("java");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.stdout, b"42");
    }

    fn missing_type(text: &str, name: &str) {
        let Some(classes) = assert_compiles_ok(&[
            ("p/B.java", "package p; public class B {}"),
            ("p/C.java", "package p; public class C extends B {}"),
            ("p/E.java", "package p; public class E extends Exception {}"),
            (
                "p/Api.java",
                "package p; public class Api {public static void run()throws E{}}",
            ),
        ]) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        write(tmp.path(), "p/C.class", &classes["p.C"]);
        write(tmp.path(), "p/Api.class", &classes["p.Api"]);
        let c = compiler(CompilerOptions {
            class_path: vec![tmp.path().into()],
            ..options()
        });
        compile(&c, "class Use {p.C c;}").expect("a mere field does not complete the hierarchy");
        let msg = source_error(compile(&c, text));
        assert!(msg.contains(&format!("cannot access {name}")), "{msg}");
    }
    #[test]
    fn required_ancestor() {
        missing_type("class Use extends p.C {}", "p.B");
    }
    #[test]
    fn required_throws() {
        missing_type("class Use {void f(){p.Api.run();}}", "p.E");
    }
    #[test]
    fn signature_array_clone_owners() {
        if shared_classpath().is_none() {
            return;
        }
        compile(&compiler(options()),"class Use {int[][] f(int[][] a){return a.clone();} byte[] g(byte[] b){return b.clone();} String[][] h(String[][] c){return c.clone();}}").expect("array descriptors are not binary names");
    }
    #[test]
    fn signature_unsupported_record() {
        let Some(home) = openjdk_25_home() else {
            return;
        };
        let c = Compiler::new(CompilerOptions {
            java_home: Some(home.clone()),
            release: Some(ristretto_compiler::SourceVersion::Java11),
            ..options()
        })
        .expect("index");
        let msg = source_error(compile(&c, "record Use(int x) {}"));
        assert!(
            msg.contains("records not supported") && !msg.contains("java.lang.Record"),
            "{msg}"
        );
    }

    #[test]
    fn anonymous_expression_ids_after_same_width_edit() {
        let Some(cp) = shared_classpath() else { return };
        let mut ws = Workspace::with_classpath(options(), cp);
        for val in ["100", "1+2", "100"] {
            let text = format!(
                "class T {{void m(){{Object a=new Object(){{int aa;}};int x={val};Object b=new Object(){{int bb;int get(){{return bb;}}}};}}}}"
            );
            ws.set_file("T.java", &text);
            let a = ws.analysis();
            assert_eq!(a.all_diagnostics(), []);
            let pos = u32::try_from(text.rfind("bb").expect("use")).expect("offset");
            let def = a.definition_at(FileId(0), pos).expect("bb");
            assert_eq!(
                def.range.start as usize,
                text.find("bb").expect("declaration")
            );
        }
    }
    #[test]
    fn reused_multi_module_output() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "s/m/module-info.java", "module m {exports p;}");
        let defs = write(d, "s/m/p/Defs.java", "package p; class Lib {}");
        let usage = write(d, "s/m/p/Use.java", "package p; class Use {Lib x;}");
        let c = compiler(modules(d));
        c.compile_paths(&[defs]).expect("initial");
        c.compile_paths(&[usage])
            .expect("reused compiler sees Lib.class");
    }
    #[test]
    fn previous_output_is_in_provider_module() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        let desc = write(
            d,
            "s/m/module-info.java",
            "module m {provides java.lang.Runnable with p.Run;}",
        );
        let run = write(
            d,
            "s/m/p/Run.java",
            "package p; public class Run implements Runnable {public void run(){}}",
        );
        compiler(modules(d)).compile_paths(&[run]).expect("initial");
        compiler(modules(d))
            .compile_paths(&[desc])
            .expect("binary provider");
    }
    fn newer_unnamed_binary(multi: bool) {
        let Some(bytes) = binary_lib() else { return };
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "s/m/module-info.java", "module m {exports p;}");
        let lib = write(
            d,
            "s/m/p/Lib.java",
            "package p; public class Lib {public static int x;}",
        );
        fs::File::options()
            .write(true)
            .open(lib)
            .expect("source")
            .set_modified(std::time::UNIX_EPOCH)
            .expect("time");
        write(d, "cp/p/Lib.class", bytes);
        let usage = write(d, "s/m/p/Use.java", "package p; class Use {int x=Lib.x;}");
        let mut opts = modules(d);
        if !multi {
            opts.module_source_path.clear();
            opts.source_path.push(d.join("s/m"));
        }
        opts.class_path.push(d.join("cp"));
        compiler(opts)
            .compile_paths(&[usage])
            .expect("named module owns source");
    }
    #[test]
    fn named_source_precedes_classpath() {
        newer_unnamed_binary(true);
    }
    #[test]
    fn single_module_source_precedes_classpath() {
        newer_unnamed_binary(false);
    }

    fn limited(
        limit: &str,
    ) -> Option<ristretto_compiler::Result<ristretto_compiler::CompileOutput>> {
        let home = openjdk_25_home()?;
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "s/app/module-info.java", "module app {requires lib;}");
        write(d, "s/lib/module-info.java", "module lib {exports p;}");
        write(d, "s/lib/p/Lib.java", LIB);
        let file = write(d, "s/app/q/T.java", "package q; class T {p.Lib l;}");
        let opts = CompilerOptions {
            java_home: Some(home.clone()),
            limit_modules: vec![limit.into()],
            ..modules(d)
        };
        Some(Compiler::new(opts).and_then(|c| c.compile_paths(&[file])))
    }
    #[test]
    fn limit_excludes_implicit_module() {
        let Some(result) = limited("java.base") else {
            return;
        };
        assert!(source_error(result).contains("module not found: lib"));
    }
    #[test]
    fn limit_allows_source_roots() {
        for limit in ["lib", "app"] {
            if let Some(result) = limited(limit) {
                result.expect("source limit");
            }
        }
    }
    #[test]
    fn limit_source_dependencies_and_added_roots() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "s/app/module-info.java", "module app {requires lib;}");
        write(
            d,
            "s/lib/module-info.java",
            "module lib {requires java.sql; exports p;}",
        );
        write(d, "s/lib/p/Lib.java", LIB);
        let file = write(d, "s/app/q/T.java", "package q; class T {p.Lib l;}");
        let build = |root: &str| {
            compiler(CompilerOptions {
                limit_modules: vec![root.into()],
                add_modules: vec!["lib".into()],
                output_dir: Some(d.join(root)),
                ..modules(d)
            })
            .compile_paths(std::slice::from_ref(&file))
        };
        build("app").expect("app's limit closure includes lib and java.sql");
        assert!(source_error(build("java.base")).contains("module not found: java.sql"));
    }
    #[test]
    fn patched_module_respects_readability() {
        let Some(home) = openjdk_25_home() else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        let opts = CompilerOptions {
            java_home: Some(home.clone()),
            patch_modules: [("java.xml".into(), vec![d.join("s")])].into(),
            ..options()
        };
        let c = Compiler::new(opts).expect("index");
        let unit = |ty: &str| {
            SourceUnit::new(
                d.join("s/q/Use.java"),
                format!("package q; class Use {{Class<?> t={ty}.class;}}"),
            )
        };
        c.compile_sources(&[unit("java.lang.String")])
            .expect("reads java.base");
        let msg = source_error(c.compile_sources(&[unit("java.sql.Connection")]));
        assert!(msg.contains("java.sql"), "{msg}");
    }
    #[test]
    fn reject_exploded_module_destination() {
        let Some(home) = openjdk_25_home() else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        let desc = write(d, "s/m/module-info.java", "module m {exports p;}");
        let file = write(d, "s/m/p/Lib.java", LIB);
        compiler(CompilerOptions {
            output_dir: Some(d.join("out")),
            ..options()
        })
        .compile_paths(&[desc, file.clone()])
        .expect("single");
        let result = Compiler::new(CompilerOptions {
            java_home: Some(home.clone()),
            ..modules(d)
        })
        .and_then(|c| c.compile_paths(&[file]));
        assert!(
            matches!(&result,Err(Error::InvalidOption(msg)) if msg.contains("exploded module")),
            "mixed output accepted"
        );
        assert!(!d.join("out/m").exists());
    }
    #[test]
    fn exported_package_only_in_source_jar() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        let desc = write(d, "s/module-info.java", "module m {exports p; opens p;}");
        jar(&d.join("src.jar"), &[("p/Lib.java", LIB.as_bytes())]);
        let out = compiler(CompilerOptions {
            source_path: vec![d.join("s"), d.join("src.jar")],
            output_dir: Some(d.join("out")),
            ..options()
        })
        .compile_paths(&[desc])
        .expect("source package");
        assert_eq!(out.diagnostics, []);
    }

    fn shadow(text: &str) {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "q/I.java", "package q; public class I {Missing broken;}");
        write(
            d,
            "p/Other.java",
            "package p; public class Other {public static class I{}}",
        );
        let c = compiler(CompilerOptions {
            source_path: vec![d.into()],
            ..options()
        });
        let out = compile(&c, &format!("package q; {text}")).expect("unrelated source");
        assert!(!out.classes.contains_key("q.I"));
    }
    #[test]
    fn static_type_shadow() {
        shadow("import static p.Other.I; class Use {I i;}");
    }
    #[test]
    fn static_field_does_not_hide_type() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        write(d, "q/I.java", "package q; public class I {}");
        write(
            d,
            "p/Other.java",
            "package p; public class Other {public static int I;}",
        );
        let c = compiler(CompilerOptions {
            source_path: vec![d.into()],
            ..options()
        });
        let out = compile(&c, "package q; import static p.Other.I; class Use {I i;}")
            .expect("field and type");
        assert!(out.classes.contains_key("q.I"));
    }
    #[test]
    fn pattern_switch_scope() {
        shadow(
            "class Use {int f(Object o){return switch(o){case String I when I.isEmpty()-> I.length(); default -> 1;};}}",
        );
    }
    #[test]
    fn pattern_exit_scope() {
        shadow(
            "class Use {int f(Object o){if(!(o instanceof String I)) return 0; return I.length();}}",
        );
    }
    #[test]
    fn pattern_branch_scope() {
        shadow(
            "class Use {int f(Object o){if(!(o instanceof String I) || I.isEmpty()) return 0; else return I.length();}}",
        );
    }
    #[test]
    fn pattern_shadow() {
        shadow("class Use {boolean f(Object o){return o instanceof String I && I.isEmpty();}}");
    }
    #[test]
    fn resource_shadow() {
        shadow(
            "class Use {void f()throws Exception{try(java.io.StringReader I=new java.io.StringReader(\"a\")){I.read();}}}",
        );
    }
    #[test]
    fn anonymous_shadow() {
        shadow("class Use {Object o=new Object(){class I{} I x;};}");
    }
    fn legacy(
        flag: &str,
        path: &str,
    ) -> Option<ristretto_compiler::Result<ristretto_compiler::CompileOutput>> {
        let home = openjdk_25_home()?;
        let mut opts = options();
        opts.java_home = Some(home.clone());
        let text = if flag == "-bootclasspath" {
            "class Use {}"
        } else if flag == "--boot-class-path" {
            "class Use {String x=\"x\".strip();}"
        } else {
            "class Use {int x=p.Lib.value();}"
        };
        Some(
            opts.apply_javac_args(&[
                "-source",
                "8",
                "-target",
                "8",
                "-Xlint:-options",
                flag,
                path,
            ])
            .and_then(|_| Compiler::new(opts))
            .and_then(|c| compile(&c, text)),
        )
    }
    fn bad_boot(flag: &str, path: &str) {
        if let Some(result) = legacy(flag, path) {
            let err = result.expect_err("bootstrap override ignored");
            assert!(err.to_string().contains("java.lang"), "{err}");
            assert!(
                err.to_string()
                    .contains("Unable to find package java.lang in platform classes"),
                "{err}"
            );
        }
    }
    #[test]
    fn empty_boot_override() {
        bad_boot("--boot-class-path", "");
    }
    #[test]
    fn missing_boot_override() {
        bad_boot("-bootclasspath", "nonexistent-boot.jar");
    }
    fn legacy_dir(flag: &str) {
        let Some(bytes) = binary_lib() else { return };
        let tmp = tempfile::tempdir().expect("dir");
        jar(&tmp.path().join("api.jar"), &[("p/Lib.class", &bytes)]);
        legacy(flag, tmp.path().to_str().expect("path"))
            .expect("jdk")
            .expect("legacy jar lookup");
    }
    #[test]
    fn extension_archives() {
        legacy_dir("-extdirs");
    }
    #[test]
    fn endorsed_archives() {
        legacy_dir("-endorseddirs");
    }
    #[test]
    fn legacy_paths_use_invocation_directory_and_precedence() {
        let Some(home) = openjdk_25_home() else {
            return;
        };
        let Some(bytes) = binary_lib() else { return };
        let Some(other) = assert_compiles_ok(&[("p/Lib.java", "package p; public class Lib {}")])
        else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let d = tmp.path();
        fs::create_dir_all(d.join("endorsed")).expect("endorsed");
        fs::create_dir_all(d.join("extensions")).expect("extensions");
        jar(&d.join("endorsed/api.zip"), &[("p/Lib.class", &bytes)]);
        jar(
            &d.join("extensions/api.jar"),
            &[("p/Lib.class", &other["p.Lib"])],
        );
        let mut opts = CompilerOptions {
            java_home: Some(home.clone()),
            ..options()
        };
        opts.apply_javac_args_in(
            &[
                "-source",
                "8",
                "-target",
                "8",
                "-extdirs",
                "extensions",
                "-endorseddirs",
                "endorsed",
            ],
            d,
        )
        .expect("options");
        compile(
            &Compiler::new(opts).expect("index"),
            "class Use {int x=p.Lib.value();}",
        )
        .expect("endorsed takes priority");
    }
    fn invalid_module(path: PathBuf) {
        let Some(cp) = shared_classpath() else { return };
        let opts = CompilerOptions {
            module_path: vec![path],
            add_modules: vec!["ALL-MODULE-PATH".into()],
            ..options()
        };
        let result = cp.with_user_classpath(&opts).and_then(|index| {
            compile(
                &Compiler::with_classpath(opts, Arc::new(index)),
                "class Use {}",
            )
        });
        let err = result.expect_err("invalid module metadata accepted");
        assert!(err.to_string().contains("module"), "{err}");
    }
    #[test]
    fn invalid_exploded_module() {
        let tmp = tempfile::tempdir().expect("dir");
        write(tmp.path(), "m/module-info.class", b"bad");
        invalid_module(tmp.path().join("m"));
        invalid_module(tmp.path().to_owned());
    }
    #[test]
    fn invalid_automatic_module_name() {
        let Some(bytes) = binary_lib() else { return };
        let tmp = tempfile::tempdir().expect("dir");
        for name in ["bad-name", "bogus.class"] {
            let path = tmp.path().join("api.jar");
            let manifest = format!("Manifest-Version: 1.0\nAutomatic-Module-Name: {name}\n\n");
            jar(
                &path,
                &[
                    ("META-INF/MANIFEST.MF", manifest.as_bytes()),
                    ("p/Lib.class", &bytes),
                ],
            );
            invalid_module(path);
        }
    }
    fn navigation(text: &str, decl: &str, usage: &str) {
        let Some(cp) = shared_classpath() else { return };
        let mut ws = Workspace::with_classpath(options(), cp);
        ws.set_file("T.java", text);
        let a = ws.analysis();
        assert_eq!(a.all_diagnostics(), []);
        let d = u32::try_from(text.find(decl).expect("decl")).expect("offset");
        let u = u32::try_from(text.rfind(usage).expect("use")).expect("offset");
        assert_eq!(
            a.definition_at(FileId(0), u).map(|s| s.range.start),
            Some(d),
            "{text}"
        );
        assert!(
            a.references(FileId(0), d)
                .iter()
                .any(|s| s.range.contains(u))
        );
    }
    #[test]
    fn method_reference_navigation() {
        navigation(
            "class T {void method(){} void method(int a){} void f(){Runnable r=this::method;}}",
            "method()",
            "method;",
        );
    }
    #[test]
    fn annotation_value_navigation() {
        navigation(
            "class T {static final int K=1; @A(K) int x;} @interface A{int value();}",
            "K=",
            "K)",
        );
    }
    #[test]
    fn annotation_default_navigation() {
        navigation(
            "class T {static final int K=1; @interface A{int value() default K;}}",
            "K=",
            "K;",
        );
    }

    #[test]
    fn corrupt_patch_module_class_does_not_fall_through() {
        let Some(cp) = shared_classpath() else { return };
        let tmp = tempfile::tempdir().expect("dir");
        let patch = tmp.path().join("patch");
        write(&patch, "java/lang/StringBuilder.class", b"corrupt");
        let mut opts = options();
        opts.patch_modules
            .insert("java.base".to_string(), vec![patch]);
        let index = cp.with_user_classpath(&opts).expect("index");
        assert!(index.load_class("java/lang/StringBuilder").is_none());
        let c = Compiler::with_classpath(opts, Arc::new(index));
        source_error(compile(
            &c,
            "class Use { StringBuilder sb = new StringBuilder(); }",
        ));
    }

    #[test]
    fn with_user_classpath_validates_and_respects_release_changes() {
        let Some(cp) = shared_classpath() else { return };
        let conflict = CompilerOptions {
            release: Some(ristretto_compiler::SourceVersion::Java8),
            no_system: true,
            ..options()
        };
        assert!(matches!(
            cp.with_user_classpath(&conflict),
            Err(Error::InvalidOption(_))
        ));

        let rel8 = CompilerOptions {
            release: Some(ristretto_compiler::SourceVersion::Java8),
            source_version: ristretto_compiler::SourceVersion::Java8,
            target_version: ristretto_compiler::TargetVersion(
                ristretto_compiler::SourceVersion::Java8,
            ),
            ..options()
        };
        let idx8 = cp.with_user_classpath(&rel8).expect("release 8 index");
        let c = Compiler::with_classpath(rel8, Arc::new(idx8));
        // `String.isBlank()` was added in Java 11 and must not resolve under `--release 8`.
        assert!(
            source_error(compile(
                &c,
                "class Use { boolean f(String s) { return s.isBlank(); } }"
            ))
            .contains("isBlank")
        );
    }

    #[test]
    fn uppercase_archive_extensions_recognized_on_module_and_class_path() {
        let Some(classes) = assert_compiles_ok(&[
            ("module-info.java", "module upper.mod { exports p; }"),
            ("p/Lib.java", LIB),
        ]) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let upper_jar = tmp.path().join("UPPER.JAR");
        jar(
            &upper_jar,
            &[
                ("module-info.class", &classes["module-info"]),
                ("p/Lib.class", &classes["p.Lib"]),
            ],
        );
        let opts = CompilerOptions {
            module_path: vec![tmp.path().to_path_buf()],
            add_modules: vec!["upper.mod".to_string()],
            ..options()
        };
        client(&compiler(opts)).expect("uppercase .JAR on module path");
    }

    #[test]
    fn loose_file_under_module_source_path_root_is_rejected() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        let loose = write(dir, "src/Loose.java", "class Loose {}");
        let opts = CompilerOptions {
            module_source_path: vec![dir.join("src")],
            output_dir: Some(dir.join("out")),
            source_files: vec![loose],
            ..options()
        };
        assert!(
            source_error(compiler(opts).compile_files())
                .contains("not in a module on the module source path")
        );
    }

    #[test]
    fn limit_modules_excludes_requires_static_for_source_modules() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        write(
            dir,
            "src/m.a/module-info.java",
            "module m.a { requires static java.sql; }",
        );
        let use_file = write(
            dir,
            "src/m.a/p/Use.java",
            "package p; public class Use { java.sql.Connection c; }",
        );
        let opts = CompilerOptions {
            module_source_path: vec![dir.join("src")],
            limit_modules: vec!["m.a".to_string()],
            output_dir: Some(dir.join("out")),
            source_files: vec![use_file],
            ..options()
        };
        assert!(source_error(compiler(opts).compile_files()).contains("java.sql"));
    }

    #[test]
    fn input_file_dedup_handles_dotdot_and_relative_aliases() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        fs::create_dir_all(dir.join("sub")).expect("mkdir");
        let direct = write(dir, "Main.java", "public class Main {}");
        let via_dotdot = dir.join("sub").join("..").join("Main.java");
        let opts = CompilerOptions {
            output_dir: Some(dir.join("out")),
            source_files: vec![direct, via_dotdot],
            ..options()
        };
        compiler(opts)
            .compile_files()
            .expect("aliased input files should deduplicate");
    }

    #[test]
    fn prefer_newer_uses_module_owner_for_binary_mtime() {
        let Some(old_classes) = assert_compiles_ok(&[
            ("module-info.java", "module m.two { exports p; }"),
            (
                "p/Helper.java",
                "package p; public class Helper { public static long val() { return 1L; } }",
            ),
        ]) else {
            return;
        };
        let Some(new_other_classes) = assert_compiles_ok(&[
            ("module-info.java", "module m.one { exports q; }"),
            (
                "p/Helper.java",
                "package p; public class Helper { public static long val() { return 1L; } }",
            ),
            ("q/Q.java", "package q; public class Q {}"),
        ]) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        // Put m.one (with a VERY NEW mtime for p/Helper.class) ahead of m.two (with OLD mtime).
        let old_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let mid_time = std::time::UNIX_EPOCH + std::time::Duration::from_mins(25_000_000);
        let new_time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);

        write(
            dir,
            "mods/m.one/module-info.class",
            &new_other_classes["module-info"],
        );
        let m1_helper = write(
            dir,
            "mods/m.one/p/Helper.class",
            &new_other_classes["p.Helper"],
        );
        fs::File::options()
            .write(true)
            .open(&m1_helper)
            .expect("open")
            .set_modified(new_time)
            .expect("mtime");

        write(
            dir,
            "mods/m.two/module-info.class",
            &old_classes["module-info"],
        );
        let m2_helper = write(dir, "mods/m.two/p/Helper.class", &old_classes["p.Helper"]);
        fs::File::options()
            .write(true)
            .open(&m2_helper)
            .expect("open")
            .set_modified(old_time)
            .expect("mtime");

        write(
            dir,
            "src/m.two/module-info.java",
            "module m.two { exports p; }",
        );
        let src_helper = write(
            dir,
            "src/m.two/p/Helper.java",
            "package p; public class Helper { public static int val() { return 1; } }",
        );
        fs::File::options()
            .write(true)
            .open(&src_helper)
            .expect("open")
            .set_modified(mid_time)
            .expect("mtime");
        let client_src = write(
            dir,
            "src/m.two/p/Client.java",
            "package p; public class Client { int x = Helper.val(); }",
        );

        let opts = CompilerOptions {
            module_source_path: vec![dir.join("src")],
            module_path: vec![dir.join("mods")],
            output_dir: Some(dir.join("out")),
            source_files: vec![client_src],
            ..options()
        };
        compiler(opts).compile_files().expect(
            "newer source in m.two must beat older m.two binary despite newer m.one binary",
        );
    }

    #[test]
    fn patch_module_transitive_source_keeps_module_owner() {
        let Some(mod_classes) = assert_compiles_ok(&[
            ("module-info.java", "module m.base { exports api; }"),
            ("api/Base.java", "package api; public class Base {}"),
        ]) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        write(
            dir,
            "mods/m.base/module-info.class",
            &mod_classes["module-info"],
        );
        write(dir, "mods/m.base/api/Base.class", &mod_classes["api.Base"]);

        // Two-hop transitive source dependency inside `--patch-module m.base=patch`.
        write(
            dir,
            "patch/api/Step1.java",
            "package api; public class Step1 { public static int v() { return Step2.val(); } }",
        );
        write(
            dir,
            "patch/api/Step2.java",
            "package api; public class Step2 { public static int val() { return 42; } }",
        );
        let mut opts = CompilerOptions {
            module_path: vec![dir.join("mods")],
            add_modules: vec!["m.base".to_string()],
            ..options()
        };
        opts.patch_modules
            .insert("m.base".to_string(), vec![dir.join("patch")]);
        compile(&compiler(opts), "class Use { int n = api.Step1.v(); }")
            .expect("transitive patch sources retain m.base module owner");
    }

    #[test]
    fn sourcepath_discovers_ctor_type_args_receiver_and_pattern_annotations() {
        if shared_classpath().is_none() {
            return;
        }
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        write(
            dir,
            "src/p/Ann1.java",
            "package p; import java.lang.annotation.*; @Target(ElementType.TYPE_USE) public @interface Ann1 {}",
        );
        write(
            dir,
            "src/p/Ann2.java",
            "package p; import java.lang.annotation.*; @Target(ElementType.LOCAL_VARIABLE) public @interface Ann2 {}",
        );
        write(
            dir,
            "src/p/ArgType.java",
            "package p; public class ArgType {}",
        );
        let main_src = write(
            dir,
            "src/p/Main.java",
            "package p;
             class Base { <T> Base() {} }
             public class Main extends Base {
                 Main() { <ArgType>super(); }
                 void m(@Ann1 Main this, Object o) {
                     if (o instanceof @Ann2 String s) {}
                 }
             }",
        );
        let opts = CompilerOptions {
            source_path: vec![dir.join("src")],
            output_dir: Some(dir.join("out")),
            source_files: vec![main_src],
            ..options()
        };
        compiler(opts).compile_files().expect(
            "sourcepath should discover explicit ctor type arg, receiver, and pattern annotations",
        );
    }

    #[test]
    fn prefer_newer_respects_dot_patch_module_root() {
        // Simulate a VFS where `read_dir_typed(".")` is empty and falls back to `""`, so
        // `SourceRootIndex` sets `use_empty_prefix = true` and yields `"p/Val.java"` without `"./"`.
        #[derive(Debug)]
        struct EmptyDotVfs(ristretto_compiler::MemoryFileSystem);
        impl ristretto_compiler::VirtualFileSystem for EmptyDotVfs {
            fn read_bytes(&self, path: &Path) -> std::io::Result<Vec<u8>> {
                self.0.read_bytes(path)
            }
            fn is_file(&self, path: &Path) -> bool {
                self.0.is_file(path)
            }
            fn is_dir(&self, path: &Path) -> bool {
                self.0.is_dir(path)
            }
            fn read_dir(&self, path: &Path) -> std::io::Result<Vec<PathBuf>> {
                if path == Path::new(".") {
                    return Ok(Vec::new());
                }
                self.0.read_dir(path)
            }
            fn read_dir_typed(&self, path: &Path) -> std::io::Result<Vec<(PathBuf, bool, bool)>> {
                if path == Path::new(".") {
                    return Ok(Vec::new());
                }
                self.0.read_dir_typed(path)
            }
        }

        let Some(mod_classes) = assert_compiles_ok(&[
            ("module-info.java", "module m.dot { exports p; }"),
            (
                "p/Val.java",
                "package p; public class Val { public static long get() { return 1L; } }",
            ),
        ]) else {
            return;
        };
        let tmp = tempfile::tempdir().expect("dir");
        let dir = tmp.path();
        write(
            dir,
            "mods/m.dot/module-info.class",
            &mod_classes["module-info"],
        );
        write(dir, "mods/m.dot/p/Val.class", &mod_classes["p.Val"]);

        let mem = ristretto_compiler::MemoryFileSystem::new();
        mem.set_text(
            "p/Val.java",
            "package p; public class Val { public static int get() { return 7; } }",
        );
        let mut opts = CompilerOptions {
            module_path: vec![dir.join("mods")],
            add_modules: vec!["m.dot".to_string()],
            prefer_source: false,
            ..options()
        };
        opts.patch_modules
            .insert("m.dot".to_string(), vec![PathBuf::from(".")]);
        let c = compiler(opts).with_vfs(Arc::new(EmptyDotVfs(mem)));
        compile(&c, "class Use { int x = p.Val.get(); }")
            .expect("patch-module m.dot=. must override binary even under -Xprefer:newer");
    }
}
