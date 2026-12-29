//! Integration tests for `ristretto_jlink` CLI (`CARGO_BIN_EXE_jlink`), plugin pipeline,
//! and end-to-end runtime boot verification against both `OpenJDK` 25 `HotSpot` and
//! `ristretto_vm` (when a local `OpenJDK` 25 installation is available).

#![cfg(feature = "cli")]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests assert invariants inside Result-returning tests"
)]

use ristretto_classfile::attributes::{
    Attribute, Instruction, LineNumber, ModuleAccessFlags, ModuleAttribute, Provides, Requires,
    RequiresFlags,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, JAVA_25, Method, MethodAccessFlags,
};
use ristretto_jimage::{Endian, Image};
use ristretto_jlink::cli::{EXIT_CMDERR, EXIT_ERROR, EXIT_OK, run};
use ristretto_jmod::{CreateOptions, create_jmod};
#[cfg(not(target_family = "wasm"))]
use ristretto_test_util::jdk::tool_path;
use std::fs;
#[cfg(not(target_family = "wasm"))]
use std::path::Path;
#[cfg(not(target_family = "wasm"))]
use std::process::Command;

fn run_cli(args: &[&str]) -> (u8, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

fn create_tempdir() -> std::io::Result<tempfile::TempDir> {
    #[cfg(target_family = "wasm")]
    {
        tempfile::tempdir_in("/tmp")
    }
    #[cfg(not(target_family = "wasm"))]
    {
        tempfile::tempdir()
    }
}

fn build_minimal_module_info(name: &str, version: &str, requires: &[&str]) -> Vec<u8> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info").unwrap_or(0);
    let attr_name = cp.add_utf8("Module").unwrap_or(0);
    let mod_idx = cp.add_module(name).unwrap_or(0);
    let ver_idx = cp.add_utf8(version).unwrap_or(0);
    let mut reqs = Vec::new();
    for &req in requires {
        reqs.push(Requires {
            index: cp.add_module(req).unwrap_or(0),
            flags: RequiresFlags::empty(),
            version_index: 0,
        });
    }
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        super_class: 0,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes: vec![Attribute::Module {
            name_index: attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index: mod_idx,
                flags: ModuleAccessFlags::empty(),
                version_index: ver_idx,
                requires: reqs,
                exports: Vec::new(),
                opens: Vec::new(),
                uses: Vec::new(),
                provides: Vec::new(),
            }),
        }],
        code_source_url: None,
    };
    let mut out = Vec::new();
    let _ = cf.to_bytes(&mut out);
    out
}

fn build_debug_class(internal_name: &str) -> Vec<u8> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(internal_name).unwrap_or(0);
    let super_class = cp.add_class("java/lang/Object").unwrap_or(0);
    let m_name = cp.add_utf8("noop").unwrap_or(0);
    let m_desc = cp.add_utf8("()V").unwrap_or(0);
    let code_name = cp.add_utf8("Code").unwrap_or(0);
    let lnt_name = cp.add_utf8("LineNumberTable").unwrap_or(0);
    let sf_name = cp.add_utf8("SourceFile").unwrap_or(0);
    let sf_val = cp.add_utf8("Sample.java").unwrap_or(0);

    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: m_name,
            descriptor_index: m_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 0,
                max_locals: 0,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: vec![Attribute::LineNumberTable {
                    name_index: lnt_name,
                    line_numbers: vec![LineNumber {
                        start_pc: 0,
                        line_number: 7,
                    }],
                }],
            }],
        }],
        attributes: vec![Attribute::SourceFile {
            name_index: sf_name,
            source_file_index: sf_val,
        }],
        code_source_url: None,
    };
    let mut out = Vec::new();
    let _ = cf.to_bytes(&mut out);
    out
}

#[test]
fn cli_help_version_list_plugins_and_error_codes() {
    // Missing --output -> exit 2
    let (code, _out, err) = run_cli(&[]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("--output must be specified"));

    // Help flags -> exit 0
    for flag in ["-h", "--help", "-?"] {
        let (code, out, err) = run_cli(&[flag]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("Usage: jlink <options>"));
        assert!(out.contains("--add-modules"));
        assert_eq!(err, "");
    }

    // --version -> exit 0
    let (code, out, err) = run_cli(&["--version"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.starts_with("25."));
    assert_eq!(err, "");

    // --list-plugins -> exit 0
    let (code, out, err) = run_cli(&["--list-plugins"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("--strip-debug"));
    assert!(out.contains("--compress"));
    assert!(out.contains("--exclude-files"));
    assert!(out.contains("--exclude-resources"));
    assert!(out.contains("--include-locales"));
    assert!(out.contains("--add-options"));
    assert!(out.contains("--vendor-version"));
    assert_eq!(err, "");

    // Unknown option -> exit 2
    let (code, _out, err) = run_cli(&["--bogus-option"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("unknown option"));
}

#[test]
#[expect(clippy::too_many_lines)]
fn cli_synthetic_link_argfile_save_opts_and_plugins() -> ristretto_jlink::Result<()> {
    let tmp = create_tempdir()?;
    let jmods_dir = tmp.path().join("jmods");
    fs::create_dir_all(&jmods_dir)?;

    // Build synthetic java.base.jmod with all sections.
    let stage = tmp.path().join("stage_base");
    let classes = stage.join("classes");
    let bin = stage.join("bin");
    let lib = stage.join("lib");
    let conf = stage.join("conf");
    let inc = stage.join("include");
    let man = stage.join("man");
    let legal = stage.join("legal");
    for d in [&classes, &bin, &lib, &conf, &inc, &man.join("man1"), &legal] {
        fs::create_dir_all(d)?;
    }
    fs::write(
        classes.join("module-info.class"),
        build_minimal_module_info("java.base", "25.0.3", &[]),
    )?;
    fs::create_dir_all(classes.join("java/lang"))?;
    fs::write(
        classes.join("java/lang/Sample.class"),
        build_debug_class("java/lang/Sample"),
    )?;
    fs::write(classes.join("java/lang/ignore.jcov"), b"jcov-data")?;
    fs::write(bin.join("java"), b"#!/bin/sh\necho hi\n")?;
    fs::write(lib.join("libcore.so"), b"ELF")?;
    fs::write(lib.join("drop.tmp"), b"temp")?;
    fs::write(conf.join("app.properties"), b"k=v\n")?;
    fs::write(inc.join("jni.h"), b"/* header */")?;
    fs::write(man.join("man1/java.1"), b"man page")?;
    fs::write(legal.join("LICENSE"), b"MIT")?;

    let _ = create_jmod(
        jmods_dir.join("java.base.jmod"),
        &CreateOptions {
            class_path: vec![classes],
            cmds: vec![bin],
            libs: vec![lib],
            config: vec![conf],
            header_files: vec![inc],
            man_pages: vec![man],
            legal_notices: vec![legal],
            target_platform: Some("linux-amd64".to_string()),
            ..CreateOptions::default()
        },
    )?;

    let out_dir = tmp.path().join("out_img");
    let save_opts = tmp.path().join("saved.opts");
    let argfile = tmp.path().join("jlink.args");
    fs::write(
        &argfile,
        format!(
            "# jlink argfile\n\
             --module-path \"{}\"\n\
             --add-modules java.base\n\
             \"--strip-\\\r\n  debug\r\n\
             --compress=zip-6\n\
             --endian big\n\
             --no-header-files\n\
             --no-man-pages\n\
             --strip-native-commands\n\
             --exclude-files=**.tmp\n\
             --exclude-resources=**.jcov\n\
             --launcher demo=java.base/java.lang.Sample\n\
             --add-options=\"-Xmx64m -Ddemo=1\"\n\
             --vendor-version=\"DemoVendor 1.0\"\n\
             --save-opts \"{}\"\n\
             --verbose\n\
             --output \"{}\"\n",
            jmods_dir.display().to_string().replace('\\', "\\\\"),
            save_opts.display().to_string().replace('\\', "\\\\"),
            out_dir.display().to_string().replace('\\', "\\\\")
        ),
    )?;

    let at_arg = format!("@{}", argfile.display());
    let (code, stdout, stderr) = run_cli(&[&at_arg]);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("java.base"));
    assert!(out_dir.join("lib/modules").is_file());
    assert!(out_dir.join("lib/libcore.so").is_file());
    assert!(!out_dir.join("lib/drop.tmp").exists());
    assert!(out_dir.join("lib/options").is_file());
    assert!(out_dir.join("conf/app.properties").is_file());
    assert!(out_dir.join("legal/java.base/LICENSE").is_file());
    assert!(!out_dir.join("include").exists());
    assert!(!out_dir.join("man").exists());
    assert!(!out_dir.join("bin/java").exists());
    assert!(out_dir.join("bin/demo").is_file());
    assert!(save_opts.is_file());

    let image = Image::from_file(&out_dir.join("lib/modules"))?;
    assert_eq!(image.endian(), Endian::Big);
    assert!(
        image
            .get_resource("/java.base/java/lang/ignore.jcov")
            .is_err()
    );
    let sample = image.get_resource("/java.base/java/lang/Sample.class")?;
    let cf = ClassFile::from_slice(sample.data())?;
    cf.verify()?;
    assert!(
        !cf.attributes
            .iter()
            .any(|a| matches!(a, Attribute::SourceFile { .. }))
    );

    // Re-running with existing output directory fails with EXIT_ERROR.
    let (code2, _out2, err2) = run_cli(&[&at_arg]);
    assert_eq!(code2, EXIT_ERROR);
    assert!(err2.contains("directory already exists"));

    // Legacy compression `--compress=2` emits deprecation warning on stderr and succeeds.
    let legacy_out = tmp.path().join("legacy_comp_img");
    let (code3, _out3, err3) = run_cli(&[
        "--module-path",
        &jmods_dir.display().to_string(),
        "--add-modules",
        "java.base",
        "--compress=2",
        "--output",
        &legacy_out.display().to_string(),
    ]);
    assert_eq!(code3, EXIT_OK);
    assert!(err3.contains("deprecated"));
    assert!(legacy_out.join("lib/modules").is_file());
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn jlink_bin() -> &'static str {
    env!("CARGO_BIN_EXE_jlink")
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_binary_help_and_version() -> std::io::Result<()> {
    let out = Command::new(jlink_bin()).arg("--version").output()?;
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("25."));

    let help = Command::new(jlink_bin()).arg("--help").output()?;
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--module-path"));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(clippy::too_many_lines)]
async fn end_to_end_openjdk25_hotspot_and_ristretto_vm_boot()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(jdk25) = ristretto_test_util::jdk::find_openjdk_25_home(
        &["java", "javac", "jar", "jimage"],
        &["jmods/java.base.jmod"],
    ) else {
        return Ok(());
    };
    let tmp = create_tempdir()?;
    let jmods = jdk25.join("jmods");

    // 1. Compile a real custom Java 25 module `demo.hello` using java.logging!
    let src_dir = tmp.path().join("src/demo.hello");
    fs::create_dir_all(src_dir.join("demo/hello"))?;
    fs::write(
        src_dir.join("module-info.java"),
        "module demo.hello {\n    requires java.logging;\n    exports demo.hello;\n}\n",
    )?;
    fs::write(
        src_dir.join("demo/hello/App.java"),
        "package demo.hello;\n\
         import java.util.logging.Logger;\n\
         public class App {\n\
             public static void main(String[] args) {\n\
                 Logger logger = Logger.getLogger(\"demo.hello\");\n\
                 System.out.println(\"HELLO_JLINK:\" + logger.getName() + \":\" + System.getProperty(\"ristretto.jlink.prop\", \"unset\"));\n\
             }\n\
         }\n",
    )?;

    let classes_out = tmp.path().join("compiled/demo.hello");
    fs::create_dir_all(&classes_out)?;
    let javac_status = Command::new(tool_path(&jdk25, "javac"))
        .arg("-d")
        .arg(&classes_out)
        .arg(src_dir.join("module-info.java"))
        .arg(src_dir.join("demo/hello/App.java"))
        .status()?;
    assert!(javac_status.success(), "javac failed compiling demo.hello");

    let mod_jar_dir = tmp.path().join("mlib");
    fs::create_dir_all(&mod_jar_dir)?;
    let demo_jar = mod_jar_dir.join("demo.hello.jar");
    let jar_status = Command::new(tool_path(&jdk25, "jar"))
        .arg("--create")
        .arg("--file")
        .arg(&demo_jar)
        .arg("--main-class")
        .arg("demo.hello.App")
        .arg("-C")
        .arg(&classes_out)
        .arg(".")
        .status()?;
    assert!(jar_status.success(), "jar failed packaging demo.hello.jar");

    // 2. Link trimmed image with our `jlink` binary:
    //    java.base + java.logging + demo.hello, --strip-debug, --compress=zip-6,
    //    --no-header-files, --no-man-pages, --vendor-version, --add-options, --launcher!
    let custom_img = tmp.path().join("trimmed_jre");
    let save_opts = tmp.path().join("trimmed.opts");
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mp_arg = format!("{}{sep}{}", jmods.display(), mod_jar_dir.display());

    let jlink_out = Command::new(jlink_bin())
        .args([
            "--module-path",
            &mp_arg,
            "--add-modules",
            "java.base,java.logging,demo.hello",
            "--strip-debug",
            "--compress=zip-6",
            "--no-header-files",
            "--no-man-pages",
            "--vendor-version=RistrettoJlink 1.0",
            "--add-options=-Dristretto.jlink.prop=booted",
            "--launcher",
            "hello=demo.hello",
            "--save-opts",
        ])
        .arg(&save_opts)
        .arg("--output")
        .arg(&custom_img)
        .output()?;
    assert!(
        jlink_out.status.success(),
        "jlink failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&jlink_out.stdout),
        String::from_utf8_lossy(&jlink_out.stderr)
    );

    // Check section trimming & metadata.
    assert!(!custom_img.join("include").exists());
    assert!(!custom_img.join("man").exists());
    assert!(custom_img.join("conf/logging.properties").is_file());
    assert!(custom_img.join("legal/java.base/LICENSE").is_file());
    assert!(custom_img.join("legal/java.logging/LICENSE").is_file());
    assert!(custom_img.join("lib/options").is_file());
    assert!(save_opts.is_file());
    let release = fs::read_to_string(custom_img.join("release"))?;
    assert!(release.contains("JAVA_VERSION=\"25."));
    assert!(release.contains("MODULES=\"java.base"));
    assert!(release.contains("java.logging"));
    assert!(release.contains("demo.hello"));

    // 3. Inspect lib/modules with ristretto_jimage AND OpenJDK 25 jimage info/list/verify!
    let jimage_path = custom_img.join("lib/modules");
    let parsed_img = Image::from_file(&jimage_path)?;
    let logger_res = parsed_img.get_resource("/java.logging/java/util/logging/Logger.class")?;
    let logger_cf = ClassFile::from_slice(logger_res.data())?;
    logger_cf.verify()?;
    assert!(
        !logger_cf
            .attributes
            .iter()
            .any(|a| matches!(a, Attribute::SourceFile { .. })),
        "--strip-debug should remove SourceFile from Logger.class"
    );
    for method in &logger_cf.methods {
        for attr in &method.attributes {
            if let Attribute::Code { attributes, .. } = attr {
                assert!(
                    !attributes
                        .iter()
                        .any(|a| matches!(a, Attribute::LineNumberTable { .. })),
                    "--strip-debug should remove LineNumberTable from Logger.class"
                );
            }
        }
    }

    let jimage_bin = tool_path(&jdk25, "jimage");
    for subcmd in ["info", "list", "verify"] {
        let res = Command::new(&jimage_bin)
            .arg(subcmd)
            .arg(&jimage_path)
            .output()?;
        assert!(
            res.status.success(),
            "OpenJDK jimage {subcmd} failed: {}",
            String::from_utf8_lossy(&res.stderr)
        );
    }

    // 4. Boot the generated <tmp>/bin/java directly with OpenJDK 25 HotSpot!
    let java_bin = tool_path(&custom_img, "java");
    let ver_out = Command::new(&java_bin).arg("-version").output()?;
    assert!(
        ver_out.status.success(),
        "HotSpot -version failed: {}",
        String::from_utf8_lossy(&ver_out.stderr)
    );
    let ver_stderr = String::from_utf8_lossy(&ver_out.stderr);
    assert!(
        ver_stderr.contains("25.") && ver_stderr.contains("RistrettoJlink 1.0"),
        "unexpected -version output: {ver_stderr}"
    );

    let mods_out = Command::new(&java_bin).arg("--list-modules").output()?;
    assert!(
        mods_out.status.success(),
        "HotSpot --list-modules failed: {}",
        String::from_utf8_lossy(&mods_out.stderr)
    );
    let mods_stdout = String::from_utf8_lossy(&mods_out.stdout);
    assert!(mods_stdout.contains("java.base@"));
    assert!(mods_stdout.contains("java.logging@"));
    assert!(mods_stdout.contains("demo.hello"));

    // 5. Execute custom launcher `<tmp>/bin/hello` directly on OpenJDK 25 HotSpot!
    let launcher_out = if cfg!(windows) {
        Command::new("cmd")
            .arg("/C")
            .arg(custom_img.join("bin/hello.bat"))
            .output()?
    } else {
        Command::new(custom_img.join("bin/hello")).output()?
    };
    assert!(
        launcher_out.status.success(),
        "custom launcher failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&launcher_out.stdout),
        String::from_utf8_lossy(&launcher_out.stderr)
    );
    let launcher_stdout = String::from_utf8_lossy(&launcher_out.stdout);
    assert!(
        launcher_stdout.contains("HELLO_JLINK:demo.hello:booted"),
        "unexpected launcher output: {launcher_stdout}"
    );

    // 6. Boot the generated image directly with `ristretto_vm`!
    let vm_config = ristretto_vm::ConfigurationBuilder::new()
        .java_home(custom_img.clone())
        .build()?;
    let vm = ristretto_vm::VM::new(vm_config).await?;
    let string_cls = vm.class("java.lang.String").await?;
    assert_eq!(string_cls.name(), "java/lang/String");
    let logger_cls = vm.class("java.util.logging.Logger").await?;
    assert_eq!(logger_cls.name(), "java/util/logging/Logger");

    // 7. Verify --compress=zip-6 shrinks lib/modules significantly compared to uncompressed!
    let uncompressed_img = tmp.path().join("uncompressed_jre");
    let uncomp_out = Command::new(jlink_bin())
        .args([
            "--module-path",
            &jmods.display().to_string(),
            "--add-modules",
            "java.base,java.logging",
            "--compress=zip-0",
            "--no-header-files",
            "--no-man-pages",
            "--output",
        ])
        .arg(&uncompressed_img)
        .output()?;
    assert!(
        uncomp_out.status.success(),
        "uncompressed jlink failed: {}",
        String::from_utf8_lossy(&uncomp_out.stderr)
    );
    let comp_size = fs::metadata(&jimage_path)?.len();
    let uncomp_size = fs::metadata(uncompressed_img.join("lib/modules"))?.len();
    assert!(
        comp_size * 10 < uncomp_size * 7,
        "expected zip-6 + strip-debug ({comp_size}) to be significantly smaller than uncompressed ({uncomp_size})"
    );

    // 8. Verify --include-locales against real jdk.localedata.jmod, --strip-native-commands,
    //    --exclude-files, --exclude-resources, and --endian big!
    verify_extra_plugins_on_jdk25(&jdk25, tmp.path())?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn verify_extra_plugins_on_jdk25(
    jdk25: &Path,
    tmp_root: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let jmods = jdk25.join("jmods");
    let out_extra = tmp_root.join("extra_plugins_jre");
    let res = Command::new(jlink_bin())
        .args([
            "--module-path",
            &jmods.display().to_string(),
            "--add-modules",
            "java.base,jdk.localedata",
            "--include-locales=en,fr-CA",
            "--strip-native-commands",
            "--no-header-files",
            "--no-man-pages",
            "--exclude-files=glob:lib/classlist",
            "--exclude-resources=glob:/java.base/sun/security/util/AuthResources_de.class",
            "--endian",
            "big",
            "--launcher",
            "custom=java.base/java.lang.Object",
            "--output",
        ])
        .arg(&out_extra)
        .output()?;
    assert!(
        res.status.success(),
        "extra plugins jlink failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    assert!(!tool_path(&out_extra, "java").exists());
    assert!(
        out_extra
            .join(if cfg!(windows) {
                "bin/custom.bat"
            } else {
                "bin/custom"
            })
            .is_file()
    );
    assert!(!out_extra.join("lib/classlist").exists());
    assert!(!out_extra.join("include").exists());
    assert!(!out_extra.join("man").exists());

    let img = Image::from_file(&out_extra.join("lib/modules"))?;
    assert_eq!(img.endian(), Endian::Big);
    assert!(
        img.get_resource("/java.base/sun/security/util/AuthResources_de.class")
            .is_err()
    );
    assert!(
        img.get_resource("/jdk.localedata/sun/text/resources/cldr/ext/FormatData_en_GB.class")
            .is_ok()
    );
    assert!(
        img.get_resource("/jdk.localedata/sun/text/resources/cldr/ext/FormatData_fr_CA.class")
            .is_ok()
    );
    assert!(
        img.get_resource("/jdk.localedata/sun/text/resources/cldr/ext/FormatData_fr.class")
            .is_ok()
    );
    assert!(
        img.get_resource("/jdk.localedata/sun/text/resources/cldr/ext/FormatData_de.class")
            .is_err()
    );
    assert!(
        img.get_resource("/jdk.localedata/sun/text/resources/cldr/ext/FormatData_ja.class")
            .is_err()
    );

    // Verify --suggest-providers finds jdk.charsets for java.nio.charset.spi.CharsetProvider.
    let suggest = Command::new(jlink_bin())
        .args([
            "--module-path",
            &jmods.display().to_string(),
            "--suggest-providers",
            "java.nio.charset.spi.CharsetProvider",
        ])
        .output()?;
    assert!(suggest.status.success());
    let suggest_stdout = String::from_utf8_lossy(&suggest.stdout);
    assert!(suggest_stdout.contains("Suggested providers:"));
    assert!(suggest_stdout.contains("jdk.charsets"));

    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn suggest_providers_respects_observable_modules_and_reports_missing_services()
-> std::io::Result<()> {
    let Some(jdk) =
        ristretto_test_util::jdk::find_openjdk_25_home(&["jlink"], &["jmods/java.base.jmod"])
    else {
        return Ok(());
    };
    let jmods = jdk.join("jmods");
    let jlink = tool_path(&jdk, "jlink");
    for services in [
        "java.util.spi.ToolProvider",
        "java.sql.Driver",
        "java.nio.charset.spi.CharsetProvider,java.util.spi.ToolProvider,example.Missing",
    ] {
        let args = [
            "--module-path",
            jmods.to_str().unwrap(),
            "--limit-modules",
            "java.base,jdk.jdeps",
            "--suggest-providers",
            services,
        ];
        let reference = Command::new(&jlink).args(args).output()?;
        assert!(reference.status.success());
        let (code, out, err) = run_cli(&args);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(
            out.lines().collect::<Vec<_>>(),
            String::from_utf8_lossy(&reference.stdout)
                .lines()
                .collect::<Vec<_>>(),
            "{services}"
        );
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn automatic_module_diagnostics_use_the_same_identity_as_openjdk() -> std::io::Result<()> {
    use std::io::Write;
    let Some(jdk) =
        ristretto_test_util::jdk::find_openjdk_25_home(&["jlink"], &["jmods/java.base.jmod"])
    else {
        return Ok(());
    };
    let workspace = create_tempdir()?;
    let system = jdk.join("jmods");
    for (name, headers, identity) in [
        ("sample-data-1.2.3.jar", "", "sample.data"),
        (
            "renamed-2.jar",
            "Automatic-Module-Name: chosen.\r\n example\r\n",
            "chosen.example",
        ),
        (
            "sections-only.jar",
            "\r\nName: data.txt\r\nAutomatic-Module-Name: other.name\r\n",
            "sections.only",
        ),
    ] {
        let directory = workspace.path().join(identity);
        fs::create_dir_all(&directory)?;
        let archive = directory.join(name);
        let mut zip = zip::ZipWriter::new(fs::File::create(&archive)?);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("META-INF/MANIFEST.MF", options)?;
        write!(zip, "Manifest-Version: 1.0\r\n{headers}\r\n")?;
        zip.start_file("data.txt", options)?;
        zip.write_all(b"module discovery")?;
        drop(zip.finish()?);
        for entry in [&archive, &directory] {
            let path = std::env::join_paths([entry, &system]).map_err(std::io::Error::other)?;
            for tool in [tool_path(&jdk, "jlink"), env!("CARGO_BIN_EXE_jlink").into()] {
                let output = Command::new(&tool)
                    .arg("--module-path")
                    .arg(&path)
                    .args(["--add-modules", identity, "--output"])
                    .arg(workspace.path().join("image"))
                    .output()?;
                let diagnostic = format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                assert!(!output.status.success());
                assert!(
                    diagnostic.contains(&format!(
                        "automatic module cannot be used with jlink: {identity} from "
                    )) && diagnostic.contains(name),
                    "{}: {diagnostic}",
                    tool.display()
                );
            }
        }
    }
    Ok(())
}

fn build_service_module_info(
    name: &str,
    requires: &[&str],
    uses: &[&str],
    provides: &[(&str, &str)],
) -> Vec<u8> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("module-info").unwrap_or(0);
    let attr_name = cp.add_utf8("Module").unwrap_or(0);
    let mod_idx = cp.add_module(name).unwrap_or(0);
    let reqs = requires
        .iter()
        .map(|req| Requires {
            index: cp.add_module(req).unwrap_or(0),
            flags: RequiresFlags::empty(),
            version_index: 0,
        })
        .collect();
    let uses_idx = uses
        .iter()
        .map(|svc| cp.add_class(svc.replace('.', "/")).unwrap_or(0))
        .collect();
    let provs = provides
        .iter()
        .map(|(svc, imp)| Provides {
            index: cp.add_class(svc.replace('.', "/")).unwrap_or(0),
            with_index: vec![cp.add_class(imp.replace('.', "/")).unwrap_or(0)],
        })
        .collect();
    let cf = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        super_class: 0,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes: vec![Attribute::Module {
            name_index: attr_name,
            module: Box::new(ModuleAttribute {
                module_name_index: mod_idx,
                flags: ModuleAccessFlags::empty(),
                version_index: 0,
                requires: reqs,
                exports: Vec::new(),
                opens: Vec::new(),
                uses: uses_idx,
                provides: provs,
            }),
        }],
        code_source_url: None,
    };
    let mut out = Vec::new();
    let _ = cf.to_bytes(&mut out);
    out
}

#[test]
fn cli_flag_parsing_error_cases() {
    // Missing argfile -> EXIT_CMDERR
    let (code, _out, err) = run_cli(&["@/nonexistent/path/jlink.args"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("Error:"));

    // Missing option value -> EXIT_CMDERR
    let (code, _out, err) = run_cli(&["--output"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("no value given"));

    // Empty CSV list -> EXIT_CMDERR
    let (code, _out, err) = run_cli(&["--add-modules", " , "]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("empty module or tag list"));

    // Invalid --exclude-jmod-section value -> EXIT_CMDERR
    let (code, _out, err) = run_cli(&["--exclude-jmod-section=bogus"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid --exclude-jmod-section"));

    // Invalid --dedup-legal-notices=value -> EXIT_CMDERR
    let (code, _out, err) = run_cli(&["--dedup-legal-notices=bogus"]);
    assert_eq!(code, EXIT_CMDERR);
    assert!(err.contains("invalid argument for --dedup-legal-notices"));
}

#[test]
fn cli_service_dedup_and_section_flags() -> ristretto_jlink::Result<()> {
    let tmp = create_tempdir()?;
    let mp = tmp.path().join("mods");
    fs::create_dir_all(mp.join("java.base"))?;
    fs::create_dir_all(mp.join("com.prov"))?;
    fs::write(
        mp.join("java.base/module-info.class"),
        build_service_module_info("java.base", &[], &["com.svc.Used"], &[]),
    )?;
    fs::write(
        mp.join("com.prov/module-info.class"),
        build_service_module_info(
            "com.prov",
            &["java.base"],
            &[],
            &[
                ("com.svc.Used", "com.prov.UsedImpl"),
                ("com.svc.Unused", "com.prov.UnusedImpl"),
            ],
        ),
    )?;
    let mp_str = mp.display().to_string();

    // --verbose + --bind-services + --exclude-jmod-section + --dedup-legal-notices + --disable-plugin
    let out1 = tmp.path().join("out1");
    let (code, stdout, stderr) = run_cli(&[
        "-p",
        &mp_str,
        "--add-modules",
        "java.base",
        "--bind-services",
        "--verbose",
        "--exclude-jmod-section=headers",
        "--exclude-jmod-section=man",
        "--dedup-legal-notices",
        "--disable-plugin",
        "strip-debug",
        "--vendor-bug-url=https://bugs.example",
        "--vendor-vm-bug-url=https://vm.example",
        "--output",
        &out1.display().to_string(),
    ]);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("Providers:"));
    assert!(stdout.contains("com.prov provides com.svc.Used used by java.base"));

    // Space-separated and `=` forms of --dedup-legal-notices error-if-not-same-content.
    let out2 = tmp.path().join("out2");
    let (code, _out, stderr) = run_cli(&[
        "--module-path",
        &mp_str,
        "--add-modules",
        "java.base",
        "--dedup-legal-notices",
        "error-if-not-same-content",
        "--output",
        &out2.display().to_string(),
    ]);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");

    let out3 = tmp.path().join("out3");
    let (code, _out, stderr) = run_cli(&[
        "--module-path",
        &mp_str,
        "--add-modules",
        "java.base",
        "--dedup-legal-notices=error-if-not-same-content",
        "--output",
        &out3.display().to_string(),
    ]);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    Ok(())
}

#[test]
fn cli_suggest_providers_unused_inline_and_discovery_error() -> ristretto_jlink::Result<()> {
    let tmp = create_tempdir()?;
    let mp = tmp.path().join("mods");
    fs::create_dir_all(mp.join("java.base"))?;
    fs::create_dir_all(mp.join("com.prov"))?;
    fs::write(
        mp.join("java.base/module-info.class"),
        build_service_module_info("java.base", &[], &["com.svc.Used"], &[]),
    )?;
    fs::write(
        mp.join("com.prov/module-info.class"),
        build_service_module_info(
            "com.prov",
            &["java.base"],
            &[],
            &[
                ("com.svc.Used", "com.prov.UsedImpl"),
                ("com.svc.Unused", "com.prov.UnusedImpl"),
            ],
        ),
    )?;
    let mp_str = mp.display().to_string();

    // --suggest-providers with unused service, inline `=` syntax, and no-argument form.
    let (code, stdout, stderr) = run_cli(&[
        "--module-path",
        &mp_str,
        "--suggest-providers=com.svc.Unused",
    ]);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("com.prov provides com.svc.Unused not used by any observable module"));

    let (code, stdout, stderr) = run_cli(&["--suggest-providers", "--module-path", &mp_str]);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("com.prov provides com.svc.Used used by java.base"));

    // --suggest-providers error when module discovery fails (duplicate modules in one directory).
    let dup_dir = tmp.path().join("dup_mods");
    fs::create_dir_all(dup_dir.join("m1"))?;
    fs::create_dir_all(dup_dir.join("m2"))?;
    let dup_mi = build_minimal_module_info("dup.mod", "1.0", &[]);
    fs::write(dup_dir.join("m1/module-info.class"), &dup_mi)?;
    fs::write(dup_dir.join("m2/module-info.class"), &dup_mi)?;
    let (code, _out, err) = run_cli(&[
        "--module-path",
        &dup_dir.display().to_string(),
        "--suggest-providers",
    ]);
    assert_eq!(code, EXIT_ERROR);
    assert!(err.contains("two versions of module dup.mod"));
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[test]
fn cli_binary_resolve_default_module_paths_variants() -> ristretto_jlink::Result<()> {
    let tmp = create_tempdir()?;

    // 1. JAVA_HOME unset -> resolve_default_module_paths returns explicit paths unchanged.
    let no_env = Command::new(jlink_bin())
        .env_remove("JAVA_HOME")
        .args(["--suggest-providers", "com.svc.Missing"])
        .output()?;
    assert!(no_env.status.success());
    assert!(String::from_utf8_lossy(&no_env.stdout).contains("No provider found for service"));

    // 2. JAVA_HOME set to dir without jmods/ subdir.
    let empty_home = tmp.path().join("empty_home");
    fs::create_dir_all(&empty_home)?;
    let no_jmods = Command::new(jlink_bin())
        .env("JAVA_HOME", &empty_home)
        .args(["--suggest-providers", "com.svc.Missing"])
        .output()?;
    assert!(no_jmods.status.success());

    // 3. JAVA_HOME with synthetic jmods/java.base.jmod providing a service.
    let fake_home = tmp.path().join("fake_jdk");
    let fake_jmods = fake_home.join("jmods");
    let stage = tmp.path().join("stage_fake_base/classes");
    fs::create_dir_all(&fake_jmods)?;
    fs::create_dir_all(&stage)?;
    fs::write(
        stage.join("module-info.class"),
        build_service_module_info(
            "java.base",
            &[],
            &[],
            &[("com.fake.DefaultSvc", "com.fake.DefaultImpl")],
        ),
    )?;
    let _ = create_jmod(
        fake_jmods.join("java.base.jmod"),
        &CreateOptions {
            class_path: vec![stage],
            ..CreateOptions::default()
        },
    )?;

    // 3a. Empty --module-path uses $JAVA_HOME/jmods automatically.
    let implicit = Command::new(jlink_bin())
        .env("JAVA_HOME", &fake_home)
        .args(["--suggest-providers", "com.fake.DefaultSvc"])
        .output()?;
    assert!(implicit.status.success());
    assert!(
        String::from_utf8_lossy(&implicit.stdout)
            .contains("java.base provides com.fake.DefaultSvc")
    );

    // 3b. Explicit --module-path lacking java.base appends $JAVA_HOME/jmods automatically.
    let extra_mp = tmp.path().join("extra_mp");
    fs::create_dir_all(extra_mp.join("com.only"))?;
    fs::write(
        extra_mp.join("com.only/module-info.class"),
        build_minimal_module_info("com.only", "1.0", &[]),
    )?;
    let fallback = Command::new(jlink_bin())
        .env("JAVA_HOME", &fake_home)
        .args([
            "--module-path",
            &extra_mp.display().to_string(),
            "--suggest-providers",
            "com.fake.DefaultSvc",
        ])
        .output()?;
    assert!(fallback.status.success());
    assert!(
        String::from_utf8_lossy(&fallback.stdout)
            .contains("java.base provides com.fake.DefaultSvc")
    );
    Ok(())
}
