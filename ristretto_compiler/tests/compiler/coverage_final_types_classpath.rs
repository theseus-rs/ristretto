//! Final-polish coverage tests targeting `classpath/index.rs`, `classpath/class_reader.rs`,
//! `classpath/signature.rs`, `types/hierarchy.rs`, `types/inference.rs`, and `types/model.rs`.

use crate::harness::{openjdk_25_home, shared_classpath};
use ahash::AHashMap;
use ristretto_compiler::ast::PrimitiveKind;
use ristretto_compiler::classpath::class_reader::BinaryClassInfo;
use ristretto_compiler::classpath::signature::{
    parse_class_signature, parse_field_signature, parse_method_signature,
};
use ristretto_compiler::types::hierarchy::{
    TypeHierarchy, capture_conversion, glb_pair, is_castable, is_erased_subtype, is_subtype,
    is_subtype_unchecked, lub, project_supertype,
};
use ristretto_compiler::types::inference::{InferenceContext, infer_diamond_type_args};
use ristretto_compiler::types::{ClassType, Type, TypeArg, TypeVar};
use ristretto_compiler::{
    AddExport, ClassPathIndex, ColorMode, Compiler, CompilerOptions, DebugInfo, ErrorFormat,
    SourceUnit, SourceVersion, Symbol, TargetVersion,
};
use smallvec::SmallVec;
use std::fs::{self, File};
use std::io::{self, Cursor, Write};
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;
use zip::ZipWriter;
use zip::write::{FullFileOptions, SimpleFileOptions};

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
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

fn write_zip_with_extra_timestamps(path: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
    let file = File::create(path)?;
    let mut writer = ZipWriter::new(file);
    for (idx, (name, bytes)) in entries.iter().enumerate() {
        let mut options = FullFileOptions::default();
        if idx % 2 == 0 {
            // ExtendedTimestamp extra field (0x5455): flags=1 (mtime present) + u32 unix secs
            let ext: [u8; 5] = [1, 0x10, 0x20, 0x30, 0x60];
            options
                .add_extra_field(0x5455, ext, false)
                .map_err(io::Error::other)?;
        } else {
            // NTFS extra field (0x000a): 4 reserved + tag(0x0001) + size(24) + mtime/atime/ctime
            let ticks: u64 = 116_444_736_000_000_000 + 17_000_000_000_000_000;
            let mut ntfs = Vec::with_capacity(32);
            ntfs.extend_from_slice(&0u32.to_le_bytes());
            ntfs.extend_from_slice(&0x0001u16.to_le_bytes());
            ntfs.extend_from_slice(&24u16.to_le_bytes());
            ntfs.extend_from_slice(&ticks.to_le_bytes());
            ntfs.extend_from_slice(&ticks.to_le_bytes());
            ntfs.extend_from_slice(&ticks.to_le_bytes());
            options
                .add_extra_field(0x000a, &ntfs, false)
                .map_err(io::Error::other)?;
        }
        writer
            .start_file(*name, options)
            .map_err(io::Error::other)?;
        writer.write_all(bytes)?;
    }
    writer.finish().map_err(io::Error::other)?;
    Ok(())
}

fn write_jmod(path: &Path, entries: &[(&str, &[u8])]) -> io::Result<()> {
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

fn compile_bytes(sources: &[(&str, &str)], with_params: bool) -> Option<Vec<(String, Vec<u8>)>> {
    let jdk_home = openjdk_25_home()?;
    let cp = shared_classpath()?;
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        parameters: with_params,
        debug_info: DebugInfo::all(),
        error_format: ErrorFormat::Classic,
        color_mode: ColorMode::Never,
        ..CompilerOptions::default()
    };
    let compiler = Compiler::with_classpath(opts, cp);
    let units: Vec<SourceUnit> = sources
        .iter()
        .map(|(p, s)| SourceUnit::new(*p, *s))
        .collect();
    let out = compiler
        .compile_sources(&units)
        .expect("fixture compilation failed");
    Some(out.classes.into_iter().collect())
}

#[test]
fn test_class_reader_rich_metadata_module_and_corrupt_inputs() {
    // Compile rich Java 25 classes with every JVM metadata attribute:
    // PermittedSubclasses, generic Record + component Signature, InnerClasses (with anonymous),
    // NestHost/NestMembers, ConstantValue, @Deprecated, @Native, nested annotation, MUTF-8 non-ASCII,
    // Exceptions, MethodParameters (-parameters), short primitive in generic sig, and Module.
    let sources = [
        (
            "demo.meta/module-info.java",
            "module demo.meta {
    requires transitive java.logging;
    exports p.api to java.base;
    opens p.api to java.base;
    uses java.lang.Runnable;
    provides java.lang.Runnable with p.api.RichSub;
}
",
        ),
        (
            "demo.meta/p/api/RichMeta.java",
            r#"package p.api;
import java.io.IOException;
import java.lang.annotation.Native;
import java.lang.annotation.Retention;
import java.lang.annotation.RetentionPolicy;
import java.util.List;

@Retention(RetentionPolicy.RUNTIME)
@interface InnerAnn { String v() default "x"; }

@Retention(RetentionPolicy.RUNTIME)
@interface OuterAnn { InnerAnn value(); }

@Retention(RetentionPolicy.RUNTIME)
@java.lang.annotation.Target({
    java.lang.annotation.ElementType.TYPE,
    java.lang.annotation.ElementType.METHOD
})
@java.lang.annotation.Repeatable(RepContainer.class)
@interface RepItem { int value(); }

@Retention(RetentionPolicy.RUNTIME)
@java.lang.annotation.Target({
    java.lang.annotation.ElementType.TYPE,
    java.lang.annotation.ElementType.METHOD
})
@interface RepContainer { RepItem[] value(); }

@Deprecated
@OuterAnn(@InnerAnn(v = "caf\u00e9\u0000"))
@RepItem(1)
@RepItem(2)
public sealed class RichMeta<T> permits RichSub {
    @Native
    public static final int NATIVE_CONST = 7;
    public static final String NON_ASCII = "caf\u00e9\u0000\ud83d\ude00";
    @Deprecated
    public List<T> genericField;

    public class InnerGen<U> {
        public short takesShort(short s, U u, T t) { return s; }
    }

    public InnerGen<String> nestedOwnerMethod(short s, List<T> items) throws IOException {
        Runnable anon = new Runnable() {
            public void run() {}
        };
        anon.run();
        return null;
    }

    public record GenRec<E>(List<E> items, short tag) {}
}
"#,
        ),
        (
            "demo.meta/p/api/RichSub.java",
            "package p.api;
public final class RichSub extends RichMeta<String> implements Runnable {
    public void run() {}
}
",
        ),
    ];

    let Some(classes) = compile_bytes(&sources, true) else {
        return;
    };
    let mut parsed_count = 0usize;
    let mut saw_module = false;
    let mut saw_record = false;
    let mut saw_sealed = false;
    for (name, bytes) in &classes {
        let info = BinaryClassInfo::parse(bytes, Some("demo.meta".to_string()))
            .unwrap_or_else(|| panic!("failed to parse emitted class {name}"));
        parsed_count += 1;
        if info.module.is_some() {
            saw_module = true;
        }
        if info.is_record() {
            saw_record = true;
        }
        if !info.permitted_subclasses.is_empty() {
            saw_sealed = true;
        }
    }
    assert!(parsed_count >= 5);
    assert!(saw_module);
    assert!(saw_record);
    assert!(saw_sealed);

    // Load the compiled classes back through ClassPathIndex into a consumer compilation
    // so parse_class_symbol & scan_*_annotations execute on every class!
    let dir = tempdir().expect("tempdir");
    let jar_path = dir.path().join("rich.jar");
    let jar_entries: Vec<(String, Vec<u8>)> = classes
        .iter()
        .map(|(n, b)| (format!("{}.class", n.replace('.', "/")), b.clone()))
        .collect();
    let jar_refs: Vec<(&str, &[u8])> = jar_entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    write_zip(&jar_path, &jar_refs).expect("write rich jar");

    let jdk_home = openjdk_25_home().expect("jdk");
    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        class_path: vec![jar_path],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let cp = ClassPathIndex::from_options(&opts).expect("cp");
    assert!(cp.load_class("p/api/RichMeta").is_some());
    assert!(cp.load_class("p/api/RichMeta$GenRec").is_some());
    assert!(cp.load_class("p/api/RichMeta$InnerGen").is_some());
    assert!(cp.load_class("p/api/RichMeta$1").is_some());

    let consumer = Compiler::with_classpath(opts, Arc::new(cp));
    let use_src = r#"
import p.api.RichMeta;
import p.api.RichSub;
class UseRich {
    void f(RichSub sub, RichMeta.GenRec<String> rec) throws Exception {
        RichMeta<String>.InnerGen<String> ig = sub.nestedOwnerMethod((short) 1, rec.items());
        short s = ig.takesShort(rec.tag(), "a", "b");
        int k = RichMeta.NATIVE_CONST + s;
        if (k == 0) {}
    }
}
"#;
    consumer
        .compile_sources(&[SourceUnit::new("UseRich.java", use_src)])
        .expect("consumer should compile against rich binary metadata");

    // Corrupt / truncated classfile inputs exercise defensive branches in class_reader.rs
    assert!(BinaryClassInfo::parse(&[], None).is_none());
    assert!(
        BinaryClassInfo::parse(&[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52, 0, 2, 99], None).is_none()
    );
    // Truncated after valid magic+version+cp_count=1+flags+this+super
    assert!(
        BinaryClassInfo::parse(
            &[0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 52, 0, 1, 0, 1, 0, 0],
            None
        )
        .is_none()
    );
}

#[test]
fn test_classpath_index_jars_manifests_mrjar_modules_jmods_and_queries() {
    let Some(jdk_home) = openjdk_25_home() else {
        return;
    };
    let dir = tempdir().expect("tempdir");

    // Compile small fixture classes
    let Some(dep_classes) = compile_bytes(
        &[
            (
                "dep/DepCls.java",
                "package dep; public class DepCls { public static int v() { return 1; } }",
            ),
            (
                "RootCls.java",
                "public class RootCls { public static int r() { return 2; } }",
            ),
            (
                "mr/Ver.java",
                "package mr; public class Ver { public static int v() { return 9; } }",
            ),
        ],
        false,
    ) else {
        return;
    };
    let find_cls = |name: &str| -> Vec<u8> {
        dep_classes
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(|| panic!("missing {name}"), |(_, b)| b.clone())
    };
    let dep_bytes = find_cls("dep.DepCls");
    let root_bytes = find_cls("RootCls");
    let mr_bytes = find_cls("mr.Ver");

    // 1. Chained manifest Class-Path JAR + malformed manifest line + multi-release JAR + zip extra timestamps
    let dep_jar = dir.path().join("dep.jar");
    write_zip_with_extra_timestamps(
        &dep_jar,
        &[
            ("dep/DepCls.class", &dep_bytes),
            ("RootCls.class", &root_bytes),
        ],
    )
    .expect("dep.jar");

    let main_jar = dir.path().join("main.jar");
    let manifest = b"Manifest-Version: 1.0\r\nMalformedLineWithoutColon\r\nMulti-Release: true\r\nClass-Path: dep.jar\r\n\r\n";
    write_zip(
        &main_jar,
        &[
            ("META-INF/MANIFEST.MF", manifest),
            ("mr/Ver.class", &mr_bytes),
            ("META-INF/versions/9/mr/Ver.class", &mr_bytes),
            ("META-INF/versions/17/mr/Ver.class", &mr_bytes),
        ],
    )
    .expect("main.jar");

    // Also a .zip classpath entry & directory with nested class & unix symlinks
    let extra_zip = dir.path().join("extra.zip");
    write_zip(&extra_zip, &[("zippkg/ZipCls.class", &dep_bytes)]).expect("extra.zip");

    let cls_dir = dir.path().join("clsdir");
    fs::create_dir_all(cls_dir.join("sub/deep")).expect("mkdir");
    fs::write(cls_dir.join("RootCls.class"), &root_bytes).expect("write root");
    fs::write(cls_dir.join("sub/deep/DepCls.class"), &dep_bytes).expect("write deep");
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(
            cls_dir.join("RootCls.class"),
            cls_dir.join("SymRoot.class"),
        );
        let sym_target = dir.path().join("symtarget");
        fs::create_dir_all(&sym_target).expect("mkdir symtarget");
        fs::write(sym_target.join("S.class"), &dep_bytes).expect("write S");
        let _ = std::os::unix::fs::symlink(&sym_target, cls_dir.join("symdir"));
    }

    // Wildcard dir/* entry + non-existent -d output dir
    let wild_dir = dir.path().join("wild");
    fs::create_dir_all(&wild_dir).expect("mkdir wild");
    fs::copy(&dep_jar, wild_dir.join("wdep.jar")).expect("copy");

    let opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        class_path: vec![main_jar, extra_zip, cls_dir, wild_dir.join("*")],
        output_dir: Some(dir.path().join("nonexistent_out")),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let cp = ClassPathIndex::from_options(&opts).expect("cp from opts");
    assert!(cp.has_class("dep/DepCls"));
    assert!(cp.has_class("mr/Ver"));
    assert!(cp.has_class("RootCls"));
    assert!(cp.load_class("dep/DepCls").is_some());
    assert!(cp.load_class("dep/DepCls").is_some()); // user_cache hit
    assert!(cp.load_class("java/lang/Object").is_some());
    assert!(cp.load_class("java/lang/Object").is_some()); // boot_cache hit
    assert!(cp.has_package("dep"));
    assert!(cp.has_package("java/util"));
    assert!(cp.has_package_prefix("java"));
    assert!(cp.has_package_prefix("dep"));
    assert!(!cp.has_package_prefix("no_such_root_xyz"));
    assert!(
        !cp.list_package_classes("dep").is_empty(),
        "expected classes in dep"
    );
    assert!(
        !cp.list_package_classes("java/util").is_empty(),
        "expected classes in java/util"
    );
    assert!(
        !cp.list_subpackages("").is_empty(),
        "expected root subpackages"
    );
    assert!(
        !cp.list_subpackages("java").is_empty(),
        "expected java subpackages"
    );
    assert!(
        !cp.search_classes_by_simple_name("DepCls", false, 10)
            .is_empty(),
        "expected DepCls search match"
    );
    assert!(
        !cp.module_exported_packages("java.base").is_empty(),
        "expected java.base exports"
    );
    assert!(!opts.requires_jvm_for_jdk(SourceVersion::Java25));

    // with_user_classpath reusing boot cache
    let cp2 = cp.with_user_classpath(&opts).expect("with_user_classpath");
    assert!(cp2.has_class("mr/Ver"));

    // 2. Module path: exploded dir module + explicit module JAR (with duplicate exports + plugin)
    // + automatic module JAR + jmod + --add-exports + --limit-modules + split package check!
    let Some(mod_a_cls) = compile_bytes(
        &[
            (
                "m.alpha/module-info.java",
                "module m.alpha {\n    exports shared.pkg;\n    exports qual.pkg to m.one;\n}\n",
            ),
            (
                "m.alpha/shared/pkg/A.java",
                "package shared.pkg; public class A {}\n",
            ),
            (
                "m.alpha/qual/pkg/Q.java",
                "package qual.pkg; public class Q {}\n",
            ),
        ],
        false,
    ) else {
        return;
    };
    let Some(mod_beta_cls) = compile_bytes(
        &[
            (
                "m.beta/module-info.java",
                "module m.beta {\n    exports shared.pkg;\n}\n",
            ),
            (
                "m.beta/shared/pkg/B.java",
                "package shared.pkg; public class B {}\n",
            ),
        ],
        false,
    ) else {
        return;
    };
    let Some(plugin_mod_cls) = compile_bytes(
        &[
            (
                "m.plug/module-info.java",
                "module m.plug {\n    provides p.Svc with p.SvcImpl;\n}\n",
            ),
            ("m.plug/p/Svc.java", "package p; public interface Svc {}\n"),
            (
                "m.plug/p/SvcImpl.java",
                "package p; public class SvcImpl implements Svc {}\n",
            ),
        ],
        false,
    ) else {
        return;
    };

    // Exploded directory module for m.alpha
    let mpath = dir.path().join("mpath");
    let alpha_dir = mpath.join("m.alpha");
    for (n, b) in &mod_a_cls {
        let rel = format!("{}.class", n.replace('.', "/"));
        let dst = alpha_dir.join(rel);
        fs::create_dir_all(dst.parent().expect("parent")).expect("mkdir");
        fs::write(dst, b).expect("write");
    }

    // Explicit module JAR for m.beta
    let beta_jar = mpath.join("m.beta.jar");
    let beta_entries: Vec<(String, Vec<u8>)> = mod_beta_cls
        .iter()
        .map(|(n, b)| (format!("{}.class", n.replace('.', "/")), b.clone()))
        .collect();
    let beta_refs: Vec<(&str, &[u8])> = beta_entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    write_zip(&beta_jar, &beta_refs).expect("beta.jar");

    // Automatic module JAR (no module-info.class)
    let auto_jar = mpath.join("auto-lib-1.2.jar");
    write_zip(&auto_jar, &[("autolib/AutoCls.class", &dep_bytes)]).expect("auto.jar");

    // JMOD file on module path
    let plug_jmod = mpath.join("m.plug.jmod");
    let plug_entries: Vec<(String, Vec<u8>)> = plugin_mod_cls
        .iter()
        .map(|(n, b)| (format!("classes/{}.class", n.replace('.', "/")), b.clone()))
        .collect();
    let plug_refs: Vec<(&str, &[u8])> = plug_entries
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    write_jmod(&plug_jmod, &plug_refs).expect("plug.jmod");

    // Test --add-exports merging (multiple targets on same package) + --limit-modules + module queries
    let mod_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_path: vec![mpath.clone()],
        add_modules: vec!["m.alpha".into(), "m.beta".into(), "m.plug".into()],
        add_exports: vec![
            AddExport {
                source_module: "m.alpha".into(),
                package: "qual.pkg".into(),
                target_module: "m.two".into(),
            },
            AddExport {
                source_module: "m.alpha".into(),
                package: "qual.pkg".into(),
                target_module: "ALL-UNNAMED".into(),
            },
        ],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let mcp = ClassPathIndex::from_options(&mod_opts).expect("module cp");
    assert!(mcp.has_module("m.alpha"));
    assert!(mcp.has_module("m.beta"));
    assert!(mcp.has_module("m.plug"));
    assert!(mcp.has_class("shared/pkg/A"));
    assert!(mcp.has_class("shared/pkg/B"));
    assert!(mcp.has_class("autolib/AutoCls"));

    // Test --limit-modules hiding m.beta
    let lim_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        module_path: vec![mpath],
        limit_modules: vec!["java.base".into(), "m.alpha".into()],
        add_modules: vec!["m.alpha".into()],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let lcp = ClassPathIndex::from_options(&lim_opts).expect("limited cp");
    assert!(lcp.has_module("m.alpha"));
    assert!(!lcp.has_module("m.beta"));

    // Test --limit-modules with nonexistent module -> InvalidOption error
    let bad_lim = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        limit_modules: vec!["no.such.module.xyz".into()],
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    assert!(ClassPathIndex::from_options(&bad_lim).is_err());

    // Test split package error + --add-exports merging (`exported_to` merge paths)
    let mcp_arc = Arc::new(mcp);
    let split_compiler = Compiler::with_classpath(mod_opts.clone(), mcp_arc.clone());
    let _ = split_compiler.compile_sources(&[SourceUnit::new(
        "UseSplit.java",
        "import shared.pkg.A; import qual.pkg.Q; class UseSplit { A a; Q q; }",
    )]);
    let mod_two_compiler = Compiler::with_classpath(mod_opts.clone(), mcp_arc.clone());
    let _ = mod_two_compiler.compile_sources(&[
        SourceUnit::new(
            "m.two/module-info.java",
            "module m.two { requires m.alpha; }",
        ),
        SourceUnit::new(
            "m.two/t/UseQual.java",
            "package t; import qual.pkg.Q; public class UseQual { Q q; }",
        ),
    ]);

    // Test requires_jvm_with_index on module path + jimage/ct.sym deep queries
    let mut plug_check_opts = mod_opts;
    plug_check_opts.plugins.push("dummy".into());
    let _ = plug_check_opts.requires_jvm_with_index(SourceVersion::Java25, Some(&mcp_arc));
    assert!(mcp_arc.has_class("java/sql/Connection"));
    assert!(!mcp_arc.has_class("java/sql/DefinitelyNoSuchClass"));
    assert!(mcp_arc.load_class("java/sql/Connection").is_some());
    assert!(mcp_arc.has_package("java/sql"));
    assert!(!mcp_arc.has_package("no/such/pkg/xyz"));
    assert!(mcp_arc.has_package_prefix("javax/xml"));
    assert!(!mcp_arc.has_package_prefix("completely_unknown_pkg_prefix"));
    assert!(
        !mcp_arc.list_package_classes("java/sql").is_empty(),
        "expected java/sql classes"
    );

    // Also exercise --release 17 ct.sym ClassPathIndex queries
    let rel17_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        release: Some(SourceVersion::Java17),
        source_version: SourceVersion::Java17,
        target_version: TargetVersion(SourceVersion::Java17),
        ..CompilerOptions::default()
    };
    let rel17_cp = ClassPathIndex::from_options(&rel17_opts).expect("ct.sym 17 cp");
    assert!(rel17_cp.has_class("java/lang/String"));
    assert!(rel17_cp.load_class("java/util/List").is_some());
    assert!(rel17_cp.has_package("java/util"));
    assert!(
        !rel17_cp.list_package_classes("java/util").is_empty(),
        "expected ct.sym java/util classes"
    );
    assert!(
        !rel17_cp.list_subpackages("java").is_empty(),
        "expected ct.sym java subpackages"
    );

    // Test pre-existing -d output directory with compiled module subdirectory
    let out_dir = dir.path().join("out_mod");
    let nested_mod = out_dir.join("m.alpha/deep/sub");
    fs::create_dir_all(&nested_mod).expect("mkdir");
    fs::write(nested_mod.join("D.class"), &dep_bytes).expect("write D");
    fs::write(out_dir.join("m.alpha/module-info.class"), &mod_a_cls[0].1).expect("write mi");
    let out_opts = CompilerOptions {
        java_home: Some(jdk_home.clone()),
        output_dir: Some(out_dir),
        source_version: SourceVersion::Java25,
        target_version: TargetVersion(SourceVersion::Java25),
        ..CompilerOptions::default()
    };
    let _ = ClassPathIndex::from_options(&out_opts).expect("out_dir cp");
}

struct MockHierarchy;

impl TypeHierarchy for MockHierarchy {
    fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
        match internal_name.as_str() {
            "java/lang/Object" => None,
            "Sub" => Some(Symbol::intern("Base")),
            "IntBox" | "StrBox" => Some(Symbol::intern("Box")),
            "CycA" => Some(Symbol::intern("CycB")),
            "CycB" => Some(Symbol::intern("CycA")),
            _ => Some(Symbol::OBJECT),
        }
    }

    fn interface_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        match internal_name.as_str() {
            "Sub" => SmallVec::from([Symbol::intern("IfaceA"), Symbol::intern("IfaceB")]),
            "Base" | "IfaceB" => SmallVec::from([Symbol::intern("IfaceA")]),
            "Outer$Inner" | "RawInner" | "Box" => SmallVec::from([Symbol::intern("GenI")]),
            _ => SmallVec::new(),
        }
    }

    fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        match internal_name.as_str() {
            "Box" | "GenI" | "Outer" | "Outer$Inner" | "Comp" => {
                SmallVec::from([Symbol::intern("T")])
            }
            "Pair" => SmallVec::from([Symbol::intern("A"), Symbol::intern("B")]),
            _ => SmallVec::new(),
        }
    }

    fn type_param_bounds(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
        match internal_name.as_str() {
            "Comp" => {
                let tv = Type::TypeVar(TypeVar {
                    name: Symbol::intern("T"),
                    owner: Symbol::intern("Comp"),
                    upper_bound: Arc::new(Type::object()),
                    lower_bound: None,
                    capture_id: 0,
                });
                SmallVec::from([Type::Class(ClassType::parameterized(
                    "Comp",
                    vec![TypeArg::Exact(tv)],
                ))])
            }
            "Box" | "GenI" | "Outer" | "Outer$Inner" => SmallVec::from([Type::object()]),
            "Pair" => SmallVec::from([Type::object(), Type::object()]),
            _ => SmallVec::new(),
        }
    }

    fn super_class_type(&self, internal_name: Symbol) -> Option<Type> {
        match internal_name.as_str() {
            "IntBox" => Some(Type::Class(ClassType::parameterized(
                "Box",
                vec![TypeArg::Exact(Type::class("java/lang/Integer"))],
            ))),
            "StrBox" => Some(Type::Class(ClassType::parameterized(
                "Box",
                vec![TypeArg::Exact(Type::string())],
            ))),
            _ => self.super_class_name(internal_name).map(Type::class_sym),
        }
    }

    fn interface_types(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
        if internal_name.as_str() == "Box" {
            let tv = Type::TypeVar(TypeVar {
                name: Symbol::intern("T"),
                owner: Symbol::intern("Box"),
                upper_bound: Arc::new(Type::object()),
                lower_bound: None,
                capture_id: 0,
            });
            return SmallVec::from([Type::Class(ClassType::parameterized(
                "GenI",
                vec![TypeArg::Exact(tv)],
            ))]);
        }
        self.interface_names(internal_name)
            .into_iter()
            .map(Type::class_sym)
            .collect()
    }

    fn is_interface(&self, internal_name: Symbol) -> bool {
        matches!(internal_name.as_str(), "IfaceA" | "IfaceB" | "GenI")
    }

    fn is_final(&self, internal_name: Symbol) -> bool {
        matches!(
            internal_name.as_str(),
            "java/lang/String" | "java/lang/Integer" | "FinalCls"
        )
    }
}

#[test]
fn test_types_hierarchy_inference_model_and_signatures() {
    let h = MockHierarchy;
    let obj = Type::object();
    let str_t = Type::string();
    let int_t = Type::class("java/lang/Integer");
    let iface_a = Type::class("IfaceA");
    let iface_b = Type::class("IfaceB");
    let sub_t = Type::class("Sub");
    let base_t = Type::class("Base");

    // hierarchy.rs: is_erased_subtype, capture_conversion (non-generic), glb_pair, project_supertype
    assert!(is_erased_subtype(
        &h,
        Symbol::intern("Sub"),
        Symbol::intern("IfaceA")
    ));
    assert!(!is_erased_subtype(
        &h,
        Symbol::intern("CycA"),
        Symbol::intern("Sub")
    ));
    let non_gen = ClassType::simple("Base");
    assert_eq!(capture_conversion(&h, &non_gen), non_gen);

    // glb_pair with Object, Error, redundant supertype, single minimal, intersection
    assert_eq!(glb_pair(&h, &obj, &Type::Error), obj);
    assert_eq!(glb_pair(&h, &iface_b, &iface_a), iface_b);
    let glb_two = glb_pair(&h, &base_t, &iface_b);
    assert!(matches!(glb_two, Type::Intersection(_)));

    // project_supertype cycle + not found
    assert!(project_supertype(&h, &ClassType::simple("CycA"), Symbol::intern("Sub")).is_none());
    assert!(project_supertype(&h, &ClassType::simple("Base"), Symbol::intern("Box")).is_none());

    // is_subtype: error array, raw inner of generic outer, raw parent, arity mismatch
    let err_arr = Type::Array(Arc::new(Type::Error));
    let str_arr = Type::Array(Arc::new(str_t.clone()));
    assert!(is_subtype(&h, &err_arr, &str_arr));
    let raw_outer_inner = ClassType::raw("Outer$Inner");
    let wild_owner = ClassType::parameterized("Outer", vec![TypeArg::unbounded()]);
    let param_inner =
        ClassType::parameterized("Outer$Inner", vec![TypeArg::unbounded()]).with_owner(wild_owner);
    assert!(is_subtype(
        &h,
        &Type::Class(raw_outer_inner.clone()),
        &Type::Class(param_inner)
    ));
    assert!(is_subtype_unchecked(
        &h,
        &Type::Class(raw_outer_inner),
        &Type::Class(
            ClassType::parameterized("Outer$Inner", vec![TypeArg::Exact(str_t.clone())])
                .with_owner(ClassType::parameterized(
                    "Outer",
                    vec![TypeArg::Exact(str_t.clone())]
                ))
        )
    ));
    let bad_arity = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(str_t.clone()), TypeArg::Exact(int_t.clone())],
    ));
    let good_box = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(str_t.clone())],
    ));
    assert!(!is_subtype(&h, &good_box, &bad_arity));
    assert!(is_subtype(
        &h,
        &good_box,
        &Type::Class(ClassType::raw("Box"))
    ));

    // is_castable: intersection target, provably distinct generic args, same_type_jls_equiv, norm_u
    let inter_target = Type::Intersection(Arc::from([base_t.clone(), iface_b]));
    assert!(is_castable(&h, &inter_target, &sub_t));
    let box_str = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(str_t.clone())],
    ));
    let box_int = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(int_t.clone())],
    ));
    assert!(!is_castable(&h, &box_str, &box_int));
    let box_wild_obj = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Wildcard {
            upper: Some(Arc::new(obj.clone())),
            lower: None,
        }],
    ));
    let box_wild_unb = Type::Class(ClassType::parameterized("Box", vec![TypeArg::unbounded()]));
    let box_super_obj = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(obj.clone())),
        }],
    ));
    let box_obj = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(obj.clone())],
    ));
    assert!(is_castable(&h, &box_wild_obj, &box_wild_unb));
    assert!(is_castable(&h, &box_super_obj, &box_obj));
    let gen_str = Type::Class(ClassType::parameterized(
        "GenI",
        vec![TypeArg::Exact(str_t.clone())],
    ));
    let gen_int = Type::Class(ClassType::parameterized(
        "GenI",
        vec![TypeArg::Exact(int_t.clone())],
    ));
    assert!(!is_castable(&h, &Type::class("IntBox"), &gen_str));
    assert!(!is_castable(&h, &gen_int, &Type::class("StrBox")));

    // Nested owner & array & intersection in same_type_jls_equiv via Box<Outer<S>.Inner<I>>
    let owner_a = ClassType::parameterized("Outer", vec![TypeArg::Exact(str_t.clone())]);
    let owner_b = ClassType::parameterized("Outer", vec![TypeArg::Exact(int_t)]);
    let nested_a = Type::Class(
        ClassType::parameterized("Outer$Inner", vec![TypeArg::Exact(str_t.clone())])
            .with_owner(owner_a),
    );
    let nested_b = Type::Class(
        ClassType::parameterized("Outer$Inner", vec![TypeArg::Exact(str_t.clone())])
            .with_owner(owner_b),
    );
    let box_nested_a = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(nested_a)],
    ));
    let box_nested_b = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(nested_b)],
    ));
    assert!(!is_castable(&h, &box_nested_a, &box_nested_b));

    let box_inter = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(inter_target.clone())],
    ));
    assert!(is_castable(&h, &box_inter, &box_inter));

    // lub & lcta_pair: wildcard super, wildcard extends Object, exact vs extends, no common super
    let box_super_sub = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(sub_t.clone())),
        }],
    ));
    let box_super_base = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Wildcard {
            upper: None,
            lower: Some(Arc::new(base_t.clone())),
        }],
    ));
    let box_ext_base = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Wildcard {
            upper: Some(Arc::new(base_t.clone())),
            lower: None,
        }],
    ));
    let _ = lub(&h, &box_super_sub, &box_super_base);
    let _ = lub(&h, &box_super_base, &box_super_sub);
    let _ = lub(&h, &box_wild_obj, &box_wild_unb);
    let _ = lub(&h, &box_ext_base, &box_str);
    let _ = lub(&h, &box_str, &box_ext_base);
    let _ = lub(&h, &Type::class("CycA"), &Type::class("Sub"));

    // inference.rs: Intersection arg, bounded TypeVar arg, wildcard upper/lower return constraints,
    // array & nested owner eq constraints, multiple lower bounds, upper eq pairs, declared bound with own var
    let t_sym = Symbol::intern("T");
    let u_sym = Symbol::intern("U");
    let tv_t = Type::TypeVar(TypeVar {
        name: t_sym,
        owner: Symbol::EMPTY,
        upper_bound: Arc::new(obj.clone()),
        lower_bound: None,
        capture_id: 0,
    });
    let tv_u = Type::TypeVar(TypeVar {
        name: u_sym,
        owner: Symbol::EMPTY,
        upper_bound: Arc::new(obj.clone()),
        lower_bound: None,
        capture_id: 0,
    });
    let mut ctx = InferenceContext::new([(t_sym, obj.clone()), (u_sym, obj.clone())]);
    ctx.constrain_subtype(&h, &inter_target, &tv_t);
    let bounded_arg = Type::TypeVar(TypeVar {
        name: Symbol::intern("K"),
        owner: Symbol::intern("External"),
        upper_bound: Arc::new(base_t.clone()),
        lower_bound: None,
        capture_id: 0,
    });
    ctx.constrain_subtype(&h, &bounded_arg, &tv_u);
    ctx.constrain_subtype(&h, &sub_t, &tv_u);
    // Array and nested-owner equality constraints
    let box_arr_t = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(Type::Array(Arc::new(tv_t.clone())))],
    ));
    let box_arr_str = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(str_arr)],
    ));
    ctx.constrain_subtype(&h, &box_arr_str, &box_arr_t);
    // Return constraints with wildcards `? extends T` and `? super U`
    let ret_ext = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Wildcard {
            upper: Some(Arc::new(tv_t.clone())),
            lower: None,
        }],
    ));
    ctx.constrain_return(&h, &ret_ext, &box_ext_base);
    ctx.constrain_return(
        &h,
        &Type::Class(ClassType::parameterized(
            "Box",
            vec![TypeArg::Exact(tv_u.clone())],
        )),
        &box_ext_base,
    );
    ctx.incorporate_bounds(&h);
    let solved = ctx.resolve(&h);
    let _ = ctx.has_conflicting_bounds(&h, &solved);

    // Self-referential declared bound `<T extends Comp<T>>` + upper eq pairs
    let comp_decl = Type::Class(ClassType::parameterized(
        "Comp",
        vec![TypeArg::Exact(tv_t.clone())],
    ));
    let mut ctx2 = InferenceContext::new([(t_sym, comp_decl), (u_sym, obj.clone())]);
    let box_t = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(tv_t.clone())],
    ));
    let box_u = Type::Class(ClassType::parameterized(
        "Box",
        vec![TypeArg::Exact(tv_u.clone())],
    ));
    ctx2.constrain_return(&h, &tv_t, &box_u);
    ctx2.constrain_return(&h, &tv_t, &box_str);
    ctx2.constrain_return(&h, &tv_u, &box_t);
    ctx2.incorporate_bounds(&h);
    let _ = ctx2.resolve(&h);

    // infer_diamond_type_args
    let _ = infer_diamond_type_args(
        &h,
        Symbol::intern("Box"),
        &[(t_sym, obj.clone())],
        std::slice::from_ref(&tv_t),
        std::slice::from_ref(&str_t),
        Some(&box_str),
    );

    // types/model.rs & classpath/signature.rs
    assert_eq!(
        Type::Primitive(PrimitiveKind::Short).erasure(),
        Type::Primitive(PrimitiveKind::Short)
    );
    assert_eq!(Type::Void.erasure(), Type::Void);
    assert_eq!(
        Type::Intersection(Arc::from([])).descriptor(),
        "Ljava/lang/Object;"
    );
    let mut map = AHashMap::new();
    map.insert(t_sym, str_t);
    assert_eq!(
        Type::Primitive(PrimitiveKind::Int).substitute_for_owner(&map, Symbol::EMPTY),
        Type::Primitive(PrimitiveKind::Int)
    );
    assert_eq!(
        Type::class("Plain").substitute_for_owner(&map, Symbol::EMPTY),
        Type::class("Plain")
    );
    assert_eq!(
        Type::class("Plain").tag_type_vars(&[t_sym], Symbol::intern("M")),
        Type::class("Plain")
    );
    let tv_with_bounds = Type::TypeVar(TypeVar {
        name: Symbol::intern("Z"),
        owner: Symbol::intern("Other"),
        upper_bound: Arc::new(base_t),
        lower_bound: Some(Arc::new(Type::Null)),
        capture_id: 1,
    });
    let _ = tv_with_bounds.substitute_for_owner(&map, Symbol::intern("Other"));

    // Signature parser: short (`S`), nested generic owners, and malformed signatures
    let msig =
        parse_method_signature("<T:Ljava/lang/Object;>(SLOuter<TT;>.Inner<Ljava/lang/String;>;)S")
            .expect("valid method sig with short and nested owner");
    assert_eq!(msig.params.len(), 2);
    let mut tv_bounds = AHashMap::new();
    tv_bounds.insert(t_sym, obj);
    let _ = Type::from_sig_type(&msig.params[1], &tv_bounds);
    assert!(parse_class_signature("<T:Ljava/lang/Object;").is_none()); // missing '>'
    assert!(parse_field_signature("LOuter<Ljava/lang/String;").is_none()); // missing '>'
    assert!(parse_field_signature("LOuter").is_none()); // missing ';'
    assert!(parse_field_signature("X").is_none()); // invalid tag
    assert!(parse_method_signature("(S)V").is_some());
}
