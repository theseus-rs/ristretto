//! Coverage tests for `ClassPathIndex` LSP lookup helpers (`search_classes_by_simple_name`,
//! `list_subpackages`, directory scanning) and `Workspace` / `Analysis` query APIs.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::assert_is_empty,
    reason = "integration tests check empty collections with assert!(v.is_empty())"
)]

use ristretto_compiler::{
    ClassPathIndex, CompilerOptions, CompletionItem, CompletionKind, SourceVersion, TargetVersion,
    TextSize, Workspace,
};
#[cfg(unix)]
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Cursor, Write};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tempfile::tempdir;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn write_zip_file(path: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let file = File::create(path)?;
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    for (name, bytes) in entries {
        writer
            .start_file(*name, options)
            .map_err(io::Error::other)?;
        writer.write_all(bytes)?;
    }
    writer.finish().map_err(io::Error::other)?;
    Ok(())
}

fn write_jmod_file(path: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let mut zip_buf = Vec::new();
    {
        let mut writer = ZipWriter::new(Cursor::new(&mut zip_buf));
        let options = SimpleFileOptions::default();
        for (name, bytes) in entries {
            writer
                .start_file(*name, options)
                .map_err(io::Error::other)?;
            writer.write_all(bytes)?;
        }
        writer.finish().map_err(io::Error::other)?;
    }
    let mut jmod_bytes = Vec::with_capacity(4 + zip_buf.len());
    jmod_bytes.extend_from_slice(b"JM\x01\x00");
    jmod_bytes.extend_from_slice(&zip_buf);
    fs::write(path, jmod_bytes)
}

fn build_archive_fixture(dir: &Path) -> Result<ClassPathIndex, Box<dyn std::error::Error>> {
    let boot_jar = dir.join("boot.jar");
    write_zip_file(
        &boot_jar,
        &[
            ("java/lang/Target.class", b""),
            ("java/util/Target.class", b""),
            ("java/io/Target.class", b""),
            ("javax/net/Target.class", b""),
            ("com/sun/demo/Target.class", b""),
            ("sun/misc/Target.class", b""),
            ("jdk/internal/misc/Target.class", b""),
            ("org/acme/Target$Inner.class", b""),
            ("org/acme/package-info.class", b""),
            ("module-info.class", b""),
            ("org/acme/Ta.class", b""),
        ],
    )?;

    let user_jar = dir.join("user.jar");
    write_zip_file(
        &user_jar,
        &[
            ("org/acme/Target.class", b""),
            ("org/beta/Target.class", b""),
            ("org/beta/TargetHelper.class", b""),
        ],
    )?;

    let user_jmod = dir.join("extra.jmod");
    write_jmod_file(
        &user_jmod,
        &[
            ("classes/jmodpkg/nested/TargetJmod.class", b""),
            ("classes/jmodpkg/nested/TargetJmod$Anon.class", b""),
        ],
    )?;

    let options = CompilerOptions {
        no_system: true,
        boot_class_path: vec![boot_jar],
        class_path: vec![user_jar, user_jmod],
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    ClassPathIndex::from_options(&options).map_err(Into::into)
}

fn openjdk_25_home() -> Option<&'static PathBuf> {
    static JDK: OnceLock<Option<PathBuf>> = OnceLock::new();
    JDK.get_or_init(|| {
        ristretto_test_util::jdk::find_openjdk_25_home(&["javac", "java"], &["lib/modules"])
    })
    .as_ref()
}

fn shared_jdk25_classpath() -> Option<Arc<ClassPathIndex>> {
    static CP: OnceLock<Option<Arc<ClassPathIndex>>> = OnceLock::new();
    CP.get_or_init(|| {
        let jdk_home = openjdk_25_home()?;
        let options = CompilerOptions {
            java_home: Some(jdk_home.clone()),
            source_version: SourceVersion::Java25,
            target_version: TargetVersion(SourceVersion::Java25),
            use_default_class_path: false,
            ..CompilerOptions::default()
        };
        ClassPathIndex::from_options(&options).ok().map(Arc::new)
    })
    .clone()
}

#[test]
fn search_classes_and_subpackages_on_empty_index() {
    let empty = ClassPathIndex::empty();
    assert!(
        empty
            .search_classes_by_simple_name("", false, 10)
            .is_empty()
    );
    assert!(empty.search_classes_by_simple_name("", true, 10).is_empty());
    assert!(
        empty
            .search_classes_by_simple_name("Object", true, 0)
            .is_empty()
    );
    assert!(
        empty
            .search_classes_by_simple_name("Object", false, 10)
            .is_empty()
    );
    assert!(empty.list_subpackages("").is_empty());
    assert!(empty.list_subpackages("java").is_empty());
}

#[test]
fn search_classes_ranking_filtering_and_archive_sources() {
    let dir = tempdir().expect("tempdir");
    let index = build_archive_fixture(dir.path()).expect("build archive fixture");

    let ranked = index.search_classes_by_simple_name("Target", true, 20);
    assert_eq!(
        ranked,
        vec![
            "java/lang/Target",
            "java/util/Target",
            "java/io/Target",
            "javax/net/Target",
            "org/acme/Target",
            "org/beta/Target",
            "com/sun/demo/Target",
            "jdk/internal/misc/Target",
            "sun/misc/Target",
        ]
    );

    assert_eq!(
        index.search_classes_by_simple_name("Target", true, 3),
        vec!["java/lang/Target", "java/util/Target", "java/io/Target"]
    );
    assert!(
        index
            .search_classes_by_simple_name("target", true, 20)
            .is_empty()
    );
    assert!(
        index
            .search_classes_by_simple_name("package-info", true, 10)
            .is_empty()
    );
    assert!(
        index
            .search_classes_by_simple_name("module-info", true, 10)
            .is_empty()
    );
    assert!(
        index
            .search_classes_by_simple_name("Target$Inner", true, 10)
            .is_empty()
    );

    let prefixed = index.search_classes_by_simple_name("tar", false, 50);
    assert!(prefixed.iter().any(|c| c == "org/beta/TargetHelper"));
    assert!(prefixed.iter().any(|c| c == "jmodpkg/nested/TargetJmod"));
    assert!(!prefixed.iter().any(|c| c == "org/acme/Ta"));
    assert!(!prefixed.iter().any(|c| c.contains('$')));

    let top = index.list_subpackages("");
    for expected in ["com", "java", "javax", "jdk", "jmodpkg", "org", "sun"] {
        assert!(
            top.iter().any(|p| p == expected),
            "missing {expected}: {top:?}"
        );
    }
    assert_eq!(index.list_subpackages("java"), vec!["io", "lang", "util"]);
    assert_eq!(index.list_subpackages("org"), vec!["acme", "beta"]);
    assert_eq!(index.list_subpackages("com/sun"), vec!["demo"]);
    assert_eq!(index.list_subpackages("jmodpkg"), vec!["nested"]);
    assert!(index.list_subpackages("nonexistent/pkg").is_empty());
}

#[test]
fn search_classes_and_subpackages_directory_scanning() {
    let dir = tempdir().expect("tempdir");
    let classes_dir = dir.path().join("classes");
    let nested_dir = classes_dir.join("demo").join("sub");
    fs::create_dir_all(&nested_dir).expect("create classes dirs");

    fs::write(classes_dir.join("RootTarget.class"), b"").expect("write root class");
    fs::write(classes_dir.join("demo").join("DirOne.class"), b"").expect("write dir class");
    fs::write(nested_dir.join("DirTarget.class"), b"").expect("write nested class");
    fs::write(nested_dir.join("DirTarget$1.class"), b"").expect("write inner class");
    fs::write(nested_dir.join("package-info.class"), b"").expect("write package-info");
    fs::write(nested_dir.join("README.txt"), b"ignored").expect("write non-class");

    #[cfg(unix)]
    {
        let bad_name = OsStr::from_bytes(b"bad\xffname.class");
        let _result = fs::write(classes_dir.join("demo").join(bad_name), b"");
    }

    let missing_out = dir.path().join("missing_out");
    let options = CompilerOptions {
        no_system: true,
        output_dir: Some(missing_out.clone()),
        class_path: vec![classes_dir, missing_out],
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let index = ClassPathIndex::from_options(&options).expect("build dir index");

    assert_eq!(
        index.search_classes_by_simple_name("RootTarget", true, 10),
        vec!["RootTarget"]
    );
    assert_eq!(
        index.search_classes_by_simple_name("DirTarget", true, 10),
        vec!["demo/sub/DirTarget"]
    );
    assert_eq!(
        index.search_classes_by_simple_name("dir", false, 10),
        vec!["demo/DirOne", "demo/sub/DirTarget"]
    );

    assert_eq!(index.list_subpackages(""), vec!["demo"]);
    assert_eq!(index.list_subpackages("demo"), vec!["sub"]);
    assert!(index.list_subpackages("demo/sub").is_empty());
    assert!(index.list_subpackages("missing").is_empty());
}

#[test]
fn search_classes_and_subpackages_ct_sym_provider() {
    let dir = tempdir().expect("tempdir");
    let fake_home = dir.path().join("jdk");
    let lib_dir = fake_home.join("lib");
    fs::create_dir_all(&lib_dir).expect("create lib dir");

    write_zip_file(
        &lib_dir.join("ct.sym"),
        &[
            ("L/java.base/java/lang/String.sig", b""),
            ("L/java.base/java/lang/String$Inner.sig", b""),
            ("L/java.base/java/util/ArrayList.sig", b""),
            ("L/java.base/java/io/File.sig", b""),
            ("L/java.sql/javax/sql/DataSource.sig", b""),
            ("L/java.base/com/sun/demo/Internal.sig", b""),
            ("L/java.base/java/lang/package-info.sig", b""),
            ("L/java.base/module-info.sig", b""),
        ],
    )
    .expect("write ct.sym");

    let options = CompilerOptions {
        java_home: Some(fake_home),
        release: Some(SourceVersion::Java21),
        source_version: SourceVersion::Java21,
        target_version: TargetVersion(SourceVersion::Java21),
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let index = ClassPathIndex::from_options(&options).expect("build ct.sym index");

    assert_eq!(
        index.search_classes_by_simple_name("String", true, 10),
        vec!["java/lang/String"]
    );
    assert_eq!(
        index.search_classes_by_simple_name("arr", false, 10),
        vec!["java/util/ArrayList"]
    );
    assert_eq!(
        index.search_classes_by_simple_name("Internal", true, 10),
        vec!["com/sun/demo/Internal"]
    );
    assert_eq!(index.list_subpackages(""), vec!["com", "java", "javax"]);
    assert_eq!(index.list_subpackages("java"), vec!["io", "lang", "util"]);
    assert_eq!(index.list_subpackages("javax"), vec!["sql"]);
}

#[test]
fn search_classes_and_subpackages_jdk25_jimage_and_observable_filter() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let Some(base_cp) = shared_jdk25_classpath() else {
        return;
    };

    let string_hits = base_cp.search_classes_by_simple_name("String", true, 20);
    assert_eq!(
        string_hits.first().map(String::as_str),
        Some("java/lang/String")
    );

    let prefix_hits = base_cp.search_classes_by_simple_name("arrayl", false, 20);
    assert!(prefix_hits.iter().any(|c| c == "java/util/ArrayList"));

    let doc_hits = base_cp.search_classes_by_simple_name("Document", true, 50);
    assert!(doc_hits.iter().any(|c| c == "org/w3c/dom/Document"));

    let roots = base_cp.list_subpackages("");
    assert!(roots.iter().any(|p| p == "java"));
    assert!(roots.iter().any(|p| p == "javax"));

    let java_pkgs = base_cp.list_subpackages("java");
    for expected in ["io", "lang", "util"] {
        assert!(java_pkgs.iter().any(|p| p == expected));
    }

    let limited_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        limit_modules: vec!["java.base".to_string()],
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let limited = base_cp
        .with_user_classpath(&limited_opts)
        .expect("build limited jimage index");

    let limited_lists = limited.search_classes_by_simple_name("List", true, 20);
    assert!(limited_lists.iter().any(|c| c == "java/util/List"));
    assert!(!limited_lists.iter().any(|c| c == "java/awt/List"));

    let limited_docs = limited.search_classes_by_simple_name("Document", true, 20);
    assert!(!limited_docs.iter().any(|c| c == "org/w3c/dom/Document"));
}

#[test]
fn workspace_accessors_header_type_use_and_array_completions() {
    let cp = shared_jdk25_classpath().unwrap_or_else(|| Arc::new(ClassPathIndex::empty()));
    let options = CompilerOptions {
        java_home: openjdk_25_home().cloned(),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        use_default_class_path: false,
        ..CompilerOptions::default()
    };
    let mut workspace = Workspace::with_classpath(options, Arc::clone(&cp));

    assert!(Arc::ptr_eq(workspace.classpath(), &cp));
    assert!(workspace.file_paths().is_empty());
    assert!(workspace.file_text(Path::new("demo/Base.java")).is_none());

    let base_src = "package demo;\npublic class Base {}\n";
    let sub_src = concat!(
        "package demo;\n",
        "public class Sub extends Base {\n",
        "    int size(int[] values) {\n",
        "        return values.length;\n",
        "    }\n",
        "}\n",
    );

    workspace.set_file("demo/Sub.java", sub_src);
    workspace.set_file("demo/Base.java", base_src);

    assert_eq!(
        workspace.file_paths(),
        vec![
            PathBuf::from("demo/Base.java"),
            PathBuf::from("demo/Sub.java"),
        ]
    );
    assert_eq!(
        workspace.file_text(Path::new("demo/Base.java")).as_deref(),
        Some(base_src)
    );
    assert_eq!(
        workspace
            .file_text(Path::new("./demo/Base.java"))
            .as_deref(),
        Some(base_src)
    );
    assert!(
        workspace
            .file_text(Path::new("demo/Missing.java"))
            .is_none()
    );

    let analysis = workspace.analysis();
    let base_id = analysis
        .file_id(Path::new("demo/Base.java"))
        .expect("base file id");
    let sub_id = analysis
        .file_id(Path::new("demo/Sub.java"))
        .expect("sub file id");

    let base_use_pos = sub_src.find("Base").expect("Base use");
    let base_use_offset = TextSize::try_from(base_use_pos).expect("offset fits u32");
    let header_decl = analysis
        .header_type_use_at(sub_id, base_use_offset)
        .expect("header type use resolves to Base");
    let base_decl_pos = base_src.find("Base").expect("Base decl");
    assert_eq!(header_decl.file, base_id);
    assert_eq!(
        header_decl.range.start,
        TextSize::try_from(base_decl_pos).expect("offset fits u32")
    );
    assert!(analysis.header_type_use_at(sub_id, 0).is_none());
    assert!(analysis.header_type_use_at(base_id, 0).is_none());

    let length_pos = sub_src.find("length").expect("length access");
    let length_offset = TextSize::try_from(length_pos).expect("offset fits u32");
    let expected = vec![CompletionItem {
        label: "length".to_string(),
        kind: CompletionKind::Field,
        detail: Some("int".to_string()),
    }];
    assert_eq!(analysis.completions_at(sub_id, length_offset), expected);
    assert_eq!(analysis.completions_at(sub_id, length_offset + 3), expected);
}
