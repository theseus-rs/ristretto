//! `OpenJDK` compatible `javap` command-line interface.

mod argfile;
mod resolver;

use crate::writer::LINE_SEPARATOR;
use crate::{Disassembler, Error, Options, Visibility};
use resolver::{ClassResolver, MultiRelease, ResolverConfig};
use ristretto_classfile::JAVA_9;
use std::io::Write;
use std::path::PathBuf;

/// `OpenJDK` `javap` exit code: success.
pub const EXIT_OK: u8 = 0;
/// `OpenJDK` `javap` exit code: class processing or verification error.
pub const EXIT_ERROR: u8 = 1;
/// `OpenJDK` `javap` exit code: bad command-line option or missing class target.
pub const EXIT_CMDERR: u8 = 2;
/// `OpenJDK` `javap` exit code: system or unexpected I/O error.
pub const EXIT_SYSERR: u8 = 3;

const HELP_TEXT: &str = "\
Usage: javap <options> <classes>
where possible options include:
  --help -help -h -?               Print this help message
  -version                         Version information
  -v  -verbose                     Print additional information
  -l                               Print line number and local variable tables, works in combination with -c
  -public                          Show only public classes and members
  -protected                       Show protected/public classes and members
  -package                         Show package/protected/public classes
                                   and members (default)
  -p  -private                     Show all classes and members
  -c                               Disassemble the code
  -s                               Print internal type signatures
  -sysinfo                         Show system info (path, size, date, SHA-256 hash)
                                   of class being processed
  -verify                          Print additional class verification info
  -constants                       Show final constants
  --module <module>  -m <module>   Specify module containing classes to be disassembled
  -J<vm-option>                    Specify a VM option
  --module-path <path>             Specify where to find application modules
  --system <jdk>                   Specify where to find system modules
  --class-path <path>              Specify where to find user class files
  -classpath <path>                Specify where to find user class files
  -cp <path>                       Specify where to find user class files
  -bootclasspath <path>            Override location of bootstrap class files
  --multi-release <version>        Specify the version to use in multi-release JAR files

GNU-style options may use = instead of whitespace to separate the name of an option
from its value.

Each class to be shown may be specified by a filename, a URL, or by its fully
qualified class name. Examples:
   path/to/MyClass.class
   jar:file:///path/to/MyJar.jar!/mypkg/MyClass.class
   java.lang.Object
";

const SHORT_USAGE: &str = "\
Usage: javap <options> <classes>
use --help for a list of possible options
";

const JAVA_SPEC_VERSION: &str = "25.0.0";
const FULL_VERSION: &str = concat!("25.0.0+ristretto-", env!("CARGO_PKG_VERSION"));

#[derive(Debug)]
enum ActionMode {
    Disassemble,
    Help,
    Version,
    FullVersion,
}

#[derive(Debug)]
struct ParsedArgs {
    mode: ActionMode,
    options: Options,
    resolver: ResolverConfig,
    classes: Vec<String>,
    warn_l_without_c: bool,
}

fn write_text(out: &mut impl Write, text: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    let text = text.replace('\n', LINE_SEPARATOR);
    out.write_all(text.as_bytes())
}

/// Run the `OpenJDK`-compatible `javap` CLI with explicit arguments and output streams.
///
/// Returns an `OpenJDK` `javap` process exit code (`0` = OK, `1` = error, `2` = CLI error, `3` =
/// system error).
pub fn run<WOut: Write, WErr: Write>(
    raw_args: &[String],
    stdout: &mut WOut,
    stderr: &mut WErr,
) -> u8 {
    if raw_args.is_empty() {
        let _ = write_text(stdout, HELP_TEXT);
        return EXIT_CMDERR;
    }

    let expanded = match argfile::expand_args(raw_args) {
        Ok(args) => args,
        Err(error) => {
            let _ = write!(stderr, "Error: {error}{LINE_SEPARATOR}");
            return EXIT_CMDERR;
        }
    };

    let parsed = match parse_args(&expanded) {
        Ok(parsed) => parsed,
        Err(ParseFailure::WithUsage(message)) => {
            let _ = write!(stderr, "Error: {message}{LINE_SEPARATOR}");
            let _ = write_text(stdout, SHORT_USAGE);
            return EXIT_CMDERR;
        }
        Err(ParseFailure::Plain(message)) => {
            let _ = write!(stderr, "Error: {message}{LINE_SEPARATOR}");
            return EXIT_CMDERR;
        }
    };

    match parsed.mode {
        ActionMode::Help => {
            let _ = write_text(stdout, HELP_TEXT);
            return EXIT_OK;
        }
        ActionMode::Version => {
            let _ = write!(stdout, "{JAVA_SPEC_VERSION}{LINE_SEPARATOR}");
            return EXIT_OK;
        }
        ActionMode::FullVersion => {
            let _ = write!(stdout, "{FULL_VERSION}{LINE_SEPARATOR}");
            return EXIT_OK;
        }
        ActionMode::Disassemble => {}
    }

    if parsed.classes.is_empty() {
        let _ = write!(stderr, "Error: no classes specified{LINE_SEPARATOR}");
        return EXIT_CMDERR;
    }

    if parsed.warn_l_without_c {
        let _ = write!(
            stderr,
            "Warning: bad combination of options: -l without -c, line number and local variable tables will not be printed{LINE_SEPARATOR}"
        );
    }

    let locator = match ClassResolver::new(parsed.resolver) {
        Ok(locator) => locator,
        Err(error) => {
            let _ = write!(stderr, "Error: {error}{LINE_SEPARATOR}");
            return EXIT_CMDERR;
        }
    };

    let disassembler = Disassembler::new(parsed.options);
    let mut exit_code = EXIT_OK;

    for target in &parsed.classes {
        let loaded = match locator.resolve(target) {
            Ok(loaded) => loaded,
            Err(error) => {
                let _ = write!(stderr, "Error: {error}{LINE_SEPARATOR}");
                exit_code = EXIT_ERROR;
                continue;
            }
        };

        let mut buffer = String::new();
        match disassembler.write_bytes(&mut buffer, &loaded.bytes, Some(&loaded.metadata)) {
            Ok(()) => {
                if let Err(io_err) = write_text(stdout, &buffer) {
                    let _ = write!(stderr, "Error: {io_err}{LINE_SEPARATOR}");
                    return EXIT_SYSERR;
                }
            }
            Err(Error::Verification(_)) => {
                if let Err(io_err) = write_text(stdout, &buffer) {
                    let _ = write!(stderr, "Error: {io_err}{LINE_SEPARATOR}");
                    return EXIT_SYSERR;
                }
                exit_code = EXIT_ERROR;
            }
            Err(Error::ClassFile(cf_err)) => {
                let _ = write!(stderr, "Error: Fatal error: {cf_err}{LINE_SEPARATOR}");
                exit_code = EXIT_ERROR;
            }
            Err(error) => {
                let _ = write!(stderr, "Error: {error}{LINE_SEPARATOR}");
                exit_code = EXIT_ERROR;
            }
        }
    }

    exit_code
}

enum ParseFailure {
    WithUsage(String),
    Plain(String),
}

#[expect(
    clippy::too_many_lines,
    reason = "sequential option dispatch matching every OpenJDK 25 javap flag"
)]
fn parse_args(args: &[String]) -> Result<ParsedArgs, ParseFailure> {
    let mut mode = ActionMode::Disassemble;
    let mut options = Options::default();
    let mut resolver = ResolverConfig::default();
    let mut classes = Vec::new();
    let mut visibility_flag: Option<(&'static str, Visibility)> = None;
    let mut literal_only = false;

    let mut idx = 0usize;
    while idx < args.len() {
        let Some(arg) = args.get(idx) else {
            break;
        };
        idx += 1;

        if literal_only || !arg.starts_with('-') || arg == "-" {
            classes.push(arg.clone());
            continue;
        }
        if arg == "--" {
            literal_only = true;
            continue;
        }

        // Split GNU-style `--option=value` only for double-dash flags.
        let (opt_name, inline_value): (&str, Option<&str>) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((name, val)) => (name, Some(val)),
                None => (arg.as_str(), None),
            }
        } else {
            (arg.as_str(), None)
        };

        // Handle `-J<vm-option>` prefix (ignored in native Rust CLI for compatibility).
        if opt_name.starts_with("-J") {
            if opt_name.len() == 2 {
                return Err(ParseFailure::WithUsage(
                    "invalid use of option: -J".to_string(),
                ));
            }
            continue;
        }

        match opt_name {
            "--help" | "-help" | "-h" | "-?" => {
                reject_unexpected_value(opt_name, inline_value)?;
                mode = ActionMode::Help;
            }
            "-version" => {
                if !matches!(mode, ActionMode::Help) {
                    mode = ActionMode::Version;
                }
            }
            "-fullversion" => {
                if !matches!(mode, ActionMode::Help | ActionMode::Version) {
                    mode = ActionMode::FullVersion;
                }
            }
            "-v" | "-verbose" => options.verbose = true,
            "-l" => options.show_line_and_local_variable_tables = true,
            "-c" => options.show_disassembled = true,
            "-s" => options.show_descriptors = true,
            "-sysinfo" => options.show_sysinfo = true,
            "-verify" => options.verify = true,
            "-constants" => options.show_constants = true,
            "-public" => {
                set_visibility(&mut visibility_flag, "-public", Visibility::Public)?;
                options.visibility = Visibility::Public;
            }
            "-protected" => {
                set_visibility(&mut visibility_flag, "-protected", Visibility::Protected)?;
                options.visibility = Visibility::Protected;
            }
            "-package" => {
                set_visibility(&mut visibility_flag, "-package", Visibility::Package)?;
                options.visibility = Visibility::Package;
            }
            "-p" => {
                set_visibility(&mut visibility_flag, "-p", Visibility::Private)?;
                options.visibility = Visibility::Private;
            }
            "-private" => {
                set_visibility(&mut visibility_flag, "-private", Visibility::Private)?;
                options.visibility = Visibility::Private;
            }
            "--module" | "-m" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                resolver.module = Some(value);
            }
            "--module-path" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                resolver.module_path = split_path_list(&value);
            }
            "--system" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                resolver.system = Some(value);
            }
            "--class-path" | "-classpath" | "-cp" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                resolver.class_path = Some(split_path_list(&value));
            }
            "-bootclasspath" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                resolver.boot_class_path = Some(split_path_list(&value));
            }
            "--multi-release" => {
                let value = take_value(opt_name, inline_value, args, &mut idx)?;
                resolver.multi_release = parse_multi_release(&value);
            }
            _ => {
                return Err(ParseFailure::WithUsage(format!("unknown option: {arg}")));
            }
        }
    }

    let warn_l_without_c = options.show_line_and_local_variable_tables
        && !options.show_disassembled
        && !options.verbose;

    Ok(ParsedArgs {
        mode,
        options,
        resolver,
        classes,
        warn_l_without_c,
    })
}

fn reject_unexpected_value(opt_name: &str, inline_value: Option<&str>) -> Result<(), ParseFailure> {
    if inline_value.is_some() {
        return Err(ParseFailure::WithUsage(format!(
            "invalid use of option: {opt_name}"
        )));
    }
    Ok(())
}

fn take_value(
    opt_name: &str,
    inline_value: Option<&str>,
    args: &[String],
    idx: &mut usize,
) -> Result<String, ParseFailure> {
    if let Some(val) = inline_value {
        return Ok(val.to_string());
    }
    let Some(next) = args.get(*idx) else {
        return Err(ParseFailure::WithUsage(format!(
            "invalid use of option: {opt_name}"
        )));
    };
    *idx += 1;
    Ok(next.clone())
}

fn set_visibility(
    slot: &mut Option<(&'static str, Visibility)>,
    flag: &'static str,
    visibility: Visibility,
) -> Result<(), ParseFailure> {
    if let Some((prev_flag, prev_vis)) = *slot {
        if prev_vis != visibility {
            return Err(ParseFailure::Plain(format!(
                "bad combination of options: {prev_flag} {flag}"
            )));
        }
    } else {
        *slot = Some((flag, visibility));
    }
    Ok(())
}

fn split_path_list(value: &str) -> Vec<PathBuf> {
    if value.is_empty() {
        return vec![PathBuf::from(".")];
    }
    let sep = if cfg!(windows) { ';' } else { ':' };
    value
        .split(sep)
        .map(|entry| {
            if entry.is_empty() {
                PathBuf::from(".")
            } else {
                PathBuf::from(entry)
            }
        })
        .collect()
}

fn parse_multi_release(value: &str) -> MultiRelease {
    if value.eq_ignore_ascii_case("base") {
        MultiRelease::Base
    } else if value.eq_ignore_ascii_case("runtime") {
        MultiRelease::Runtime
    } else if let Ok(ver) = value.parse::<u16>() {
        if ver >= JAVA_9.java() {
            MultiRelease::Version(ver)
        } else {
            MultiRelease::Base
        }
    } else {
        MultiRelease::Base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Version};

    struct MaybeFailWriter {
        buf: Vec<u8>,
        fail: bool,
    }

    impl MaybeFailWriter {
        fn ok() -> Self {
            Self {
                buf: Vec::new(),
                fail: false,
            }
        }

        fn failing() -> Self {
            Self {
                buf: Vec::new(),
                fail: true,
            }
        }
    }

    impl Write for MaybeFailWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.fail {
                return Err(std::io::Error::other("simulated write failure"));
            }
            self.buf.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn covers_cli_run_paths_in_single_writer_instantiation() {
        #[cfg(target_family = "wasm")]
        let dir =
            tempfile::tempdir_in(std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".to_string()))
                .unwrap();
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir().unwrap();

        // Build a valid class file
        let mut cp = ConstantPool::default();
        let this_cls = cp.add_class("Demo").unwrap();
        let super_cls = cp.add_class("java/lang/Object").unwrap();
        let valid_cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp.clone(),
            access_flags: ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut valid_bytes = Vec::new();
        valid_cf.to_bytes(&mut valid_bytes).unwrap();
        let valid_path = dir.path().join("Demo.class");
        std::fs::write(&valid_path, &valid_bytes).unwrap();

        // Build an unverifiable class file (INTERFACE without ABSTRACT)
        let bad_verify_cf = ClassFile {
            version: Version::Java21 { minor: 0 },
            constant_pool: cp,
            access_flags: ClassAccessFlags::INTERFACE | ClassAccessFlags::FINAL,
            this_class: this_cls,
            super_class: super_cls,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut bad_verify_bytes = Vec::new();
        bad_verify_cf.to_bytes(&mut bad_verify_bytes).unwrap();
        let bad_verify_path = dir.path().join("BadVerify.class");
        std::fs::write(&bad_verify_path, &bad_verify_bytes).unwrap();

        // Corrupt class file
        let corrupt_path = dir.path().join("Corrupt.class");
        std::fs::write(&corrupt_path, b"not a class").unwrap();

        let s = |v: &str| v.to_string();
        let valid_str = valid_path.to_str().unwrap().to_string();
        let bad_verify_str = bad_verify_path.to_str().unwrap().to_string();
        let corrupt_str = corrupt_path.to_str().unwrap().to_string();

        // 1. Empty args, --help, --version, -fullversion, invalid arg, invalid --system, -l without -c, no classes
        for (args, expected) in [
            (vec![], EXIT_CMDERR),
            (vec![s("-help")], EXIT_OK),
            (vec![s("-version")], EXIT_OK),
            (vec![s("-fullversion")], EXIT_OK),
            (vec![s("-bogus")], EXIT_CMDERR),
            (
                vec![s("-public"), s("-private"), valid_str.clone()],
                EXIT_CMDERR,
            ),
            (
                vec![s("--system"), s("/no/such/jdk/dir"), valid_str.clone()],
                EXIT_CMDERR,
            ),
            (vec![s("-v")], EXIT_CMDERR),
            (vec![s("-l"), valid_str.clone()], EXIT_OK),
            (vec![s("NonExistentClass999")], EXIT_ERROR),
            (vec![corrupt_str], EXIT_ERROR),
            (vec![s("-verify"), bad_verify_str.clone()], EXIT_ERROR),
            (vec![s("-v"), valid_str.clone()], EXIT_OK),
        ] {
            let mut out = MaybeFailWriter::ok();
            let mut err = MaybeFailWriter::ok();
            let code = run(&args, &mut out, &mut err);
            assert_eq!(code, expected, "args={args:?}");
        }

        // 2. Argfile error
        let mut out = MaybeFailWriter::ok();
        let mut err = MaybeFailWriter::ok();
        assert_eq!(
            run(&[s("@/no/such/argfile_xyz")], &mut out, &mut err),
            EXIT_CMDERR
        );

        // 3. Failing stdout on Ok(()) and on Error::Verification(_)
        let mut out = MaybeFailWriter::failing();
        let mut err = MaybeFailWriter::ok();
        assert_eq!(run(&[valid_str], &mut out, &mut err), EXIT_SYSERR);

        let mut out = MaybeFailWriter::failing();
        let mut err = MaybeFailWriter::ok();
        assert_eq!(
            run(&[s("-verify"), bad_verify_str], &mut out, &mut err),
            EXIT_SYSERR
        );
    }
}
