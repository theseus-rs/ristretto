use crate::JavadocError;
use ristretto_gc::GarbageCollector;
use ristretto_vm::{
    ConfigurationBuilder, ModuleExport, ModuleOpens, ModulePatch, ModuleRead, VerifyMode,
};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use tracing::debug;

/// CLI arguments separated into JVM launcher options (from `-J<option>`) and `javadoc` tool
/// arguments.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedCliArguments {
    /// JVM options stripped of their leading `-J` prefix.
    pub vm_options: Vec<String>,
    /// Remaining arguments to forward directly to `javadoc`.
    pub tool_arguments: Vec<OsString>,
}

/// Split `-J<vm-option>` flags from standard `javadoc` command-line arguments.
///
/// # Errors
///
/// Returns [`JavadocError::InvalidVmOption`] if a bare `-J` argument without an attached flag is
/// encountered (matching `OpenJDK` launcher behavior).
pub fn split_vm_options<S>(arguments: &[S]) -> Result<ParsedCliArguments, JavadocError>
where
    S: AsRef<OsStr>,
{
    let mut parsed = ParsedCliArguments::default();
    for argument in arguments {
        let os_str = argument.as_ref();
        if let Some(text) = os_str.to_str()
            && let Some(option) = text.strip_prefix("-J")
        {
            if option.is_empty() {
                return Err(JavadocError::InvalidVmOption(
                    "Error: The -J option should not be followed by a space.".to_string(),
                ));
            }
            parsed.vm_options.push(option.to_string());
            continue;
        }
        parsed.tool_arguments.push(os_str.to_os_string());
    }
    Ok(parsed)
}

/// Apply parsed `-J` JVM options to a [`ConfigurationBuilder`].
///
/// Supports `-D<key>=<value>`, `-Xmx<size>`, `-Xms<size>`, `-Xss<size>`, `-Xint`, `-Xbatch`,
/// `-Xverify:<mode>`, `-noverify`, `--enable-preview`, `--finalization=<mode>`,
/// `--add-exports`, `--add-opens`, `--add-reads`, `--add-modules`, `--limit-modules`,
/// `--patch-module`, `--module-path`/`-p`, and `--upgrade-module-path`.
///
/// # Errors
///
/// Returns [`JavadocError::InvalidVmOption`] if an option has a malformed value or missing
/// required argument.
pub fn apply_vm_options(
    mut builder: ConfigurationBuilder,
    vm_options: &[String],
) -> Result<ConfigurationBuilder, JavadocError> {
    let mut max_heap_bytes: Option<usize> = None;
    let mut index = 0;

    while let Some(option) = vm_options.get(index) {
        index += 1;

        if let Some(property) = option.strip_prefix("-D") {
            let (key, value) = property.split_once('=').unwrap_or((property, ""));
            if key.is_empty() {
                return Err(JavadocError::InvalidVmOption(format!(
                    "Invalid system property: {option}"
                )));
            }
            builder = builder.add_system_property(key, value);
        } else if let Some(size) = option.strip_prefix("-Xmx") {
            let bytes = parse_memory_size(size).ok_or_else(|| {
                JavadocError::InvalidVmOption(format!("Invalid maximum heap size: {option}"))
            })?;
            max_heap_bytes = Some(bytes);
        } else if let Some(size) = option.strip_prefix("-Xms") {
            let _bytes = parse_memory_size(size).ok_or_else(|| {
                JavadocError::InvalidVmOption(format!("Invalid initial heap size: {option}"))
            })?;
        } else if let Some(size) = option.strip_prefix("-Xss") {
            let bytes = parse_memory_size(size).ok_or_else(|| {
                JavadocError::InvalidVmOption(format!("Invalid thread stack size: {option}"))
            })?;
            builder = builder.max_java_stack_size(bytes);
        } else if option == "-Xint" {
            builder = builder.interpreted(true);
        } else if option == "-Xbatch" {
            builder = builder.batch_compilation(false);
        } else if option == "-noverify" || option == "-Xverify:none" {
            builder = builder.verify_mode(VerifyMode::None);
        } else if option == "-Xverify:remote" {
            builder = builder.verify_mode(VerifyMode::Remote);
        } else if option == "-Xverify:all" {
            builder = builder.verify_mode(VerifyMode::All);
        } else if option == "--enable-preview" {
            builder = builder.preview_features();
        } else if let Some(mode) = option.strip_prefix("--finalization=") {
            match mode {
                "enabled" => builder = builder.finalization_enabled(true),
                "disabled" => builder = builder.finalization_enabled(false),
                _ => {
                    return Err(JavadocError::InvalidVmOption(format!(
                        "Invalid finalization mode: {option}"
                    )));
                }
            }
        } else {
            builder = apply_module_option(builder, option, vm_options, &mut index)?;
        }
    }

    if let Some(bytes) = max_heap_bytes {
        let gc_config = ristretto_gc::ConfigurationBuilder::new()
            .max_heap_bytes(bytes)
            .build();
        builder = builder.garbage_collector(GarbageCollector::with_config(gc_config));
    }

    Ok(builder)
}

fn apply_module_option(
    mut builder: ConfigurationBuilder,
    option: &str,
    vm_options: &[String],
    index: &mut usize,
) -> Result<ConfigurationBuilder, JavadocError> {
    if let Some(value) = take_option_value(option, "--add-exports", vm_options, index)? {
        for export in parse_exports(&value)? {
            builder = builder.add_export(export);
        }
    } else if let Some(value) = take_option_value(option, "--add-opens", vm_options, index)? {
        for opens in parse_opens(&value)? {
            builder = builder.add_opens(opens);
        }
    } else if let Some(value) = take_option_value(option, "--add-reads", vm_options, index)? {
        for read in parse_reads(&value)? {
            builder = builder.add_read(read);
        }
    } else if let Some(value) = take_option_value(option, "--add-modules", vm_options, index)? {
        for module in value.split(',').filter(|item| !item.is_empty()) {
            builder = builder.add_module(module);
        }
    } else if let Some(value) = take_option_value(option, "--limit-modules", vm_options, index)? {
        for module in value.split(',').filter(|item| !item.is_empty()) {
            builder = builder.limit_module(module);
        }
    } else if let Some(value) = take_option_value(option, "--patch-module", vm_options, index)? {
        builder = builder.add_patch(parse_patch(&value)?);
    } else if let Some(value) = take_option_value(option, "--module-path", vm_options, index)? {
        for path in split_path_list(&value) {
            builder = builder.add_module_path(path);
        }
    } else if let Some(value) = take_option_value(option, "-p", vm_options, index)? {
        for path in split_path_list(&value) {
            builder = builder.add_module_path(path);
        }
    } else if let Some(value) =
        take_option_value(option, "--upgrade-module-path", vm_options, index)?
    {
        for path in split_path_list(&value) {
            builder = builder.add_upgrade_module_path(path);
        }
    } else {
        debug!("Ignoring unsupported -J VM option: {option}");
    }
    Ok(builder)
}

fn take_option_value(
    option: &str,
    flag: &str,
    vm_options: &[String],
    index: &mut usize,
) -> Result<Option<String>, JavadocError> {
    if let Some(rest) = option.strip_prefix(flag) {
        if let Some(value) = rest.strip_prefix('=') {
            return Ok(Some(value.to_string()));
        }
        if rest.is_empty() {
            let Some(next) = vm_options.get(*index) else {
                return Err(JavadocError::InvalidVmOption(format!(
                    "Option {flag} requires an argument"
                )));
            };
            *index += 1;
            return Ok(Some(next.clone()));
        }
    }
    Ok(None)
}

fn parse_memory_size(text: &str) -> Option<usize> {
    if text.is_empty() {
        return None;
    }
    let (digits, multiplier): (&str, u64) = if let Some(digits) = text.strip_suffix(['k', 'K']) {
        (digits, 1024)
    } else if let Some(digits) = text.strip_suffix(['m', 'M']) {
        (digits, 1024 * 1024)
    } else if let Some(digits) = text.strip_suffix(['g', 'G']) {
        (digits, 1024 * 1024 * 1024)
    } else if let Some(digits) = text.strip_suffix(['t', 'T']) {
        (digits, 1024 * 1024 * 1024 * 1024)
    } else {
        (text, 1)
    };
    if digits.is_empty() {
        return None;
    }
    let value: u64 = digits.parse().ok()?;
    if value == 0 {
        return None;
    }
    let bytes = value.checked_mul(multiplier)?;
    usize::try_from(bytes).ok()
}

fn parse_exports(spec: &str) -> Result<Vec<ModuleExport>, JavadocError> {
    let Some((source_pkg, targets)) = spec.split_once('=') else {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-exports: {spec}"
        )));
    };
    let Some((module, package)) = source_pkg.split_once('/') else {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-exports: {spec}"
        )));
    };
    if module.is_empty() || package.is_empty() || targets.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-exports: {spec}"
        )));
    }
    let exports: Vec<ModuleExport> = targets
        .split(',')
        .filter(|target| !target.is_empty())
        .map(|target| ModuleExport::new(module, package, target))
        .collect();
    if exports.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-exports: {spec}"
        )));
    }
    Ok(exports)
}

fn parse_opens(spec: &str) -> Result<Vec<ModuleOpens>, JavadocError> {
    let Some((source_pkg, targets)) = spec.split_once('=') else {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-opens: {spec}"
        )));
    };
    let Some((module, package)) = source_pkg.split_once('/') else {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-opens: {spec}"
        )));
    };
    if module.is_empty() || package.is_empty() || targets.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-opens: {spec}"
        )));
    }
    let opens: Vec<ModuleOpens> = targets
        .split(',')
        .filter(|target| !target.is_empty())
        .map(|target| ModuleOpens::new(module, package, target))
        .collect();
    if opens.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-opens: {spec}"
        )));
    }
    Ok(opens)
}

fn parse_reads(spec: &str) -> Result<Vec<ModuleRead>, JavadocError> {
    let Some((source, targets)) = spec.split_once('=') else {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-reads: {spec}"
        )));
    };
    if source.is_empty() || targets.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-reads: {spec}"
        )));
    }
    let reads: Vec<ModuleRead> = targets
        .split(',')
        .filter(|target| !target.is_empty())
        .map(|target| ModuleRead::new(source, target))
        .collect();
    if reads.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --add-reads: {spec}"
        )));
    }
    Ok(reads)
}

fn parse_patch(spec: &str) -> Result<ModulePatch, JavadocError> {
    let Some((module, path)) = spec.split_once('=') else {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --patch-module: {spec}"
        )));
    };
    if module.is_empty() || path.is_empty() {
        return Err(JavadocError::InvalidVmOption(format!(
            "Unable to parse --patch-module: {spec}"
        )));
    }
    Ok(ModulePatch::new(module, path))
}

fn split_path_list(value: &str) -> Vec<PathBuf> {
    #[cfg(target_os = "wasi")]
    {
        value
            .split(':')
            .filter(|entry| !entry.is_empty())
            .map(PathBuf::from)
            .collect()
    }
    #[cfg(not(target_os = "wasi"))]
    {
        std::env::split_paths(value)
            .filter(|path| !path.as_os_str().is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts parsed options"
    )]
    fn test_split_vm_options() -> Result<(), JavadocError> {
        let args = [
            "-J-Duser.language=en",
            "-d",
            "out",
            "-J-Xmx512m",
            "-J--add-exports=java.base/java.lang=ALL-UNNAMED",
            "Hello.java",
        ];
        let parsed = split_vm_options(&args)?;
        assert_eq!(
            vec![
                "-Duser.language=en",
                "-Xmx512m",
                "--add-exports=java.base/java.lang=ALL-UNNAMED",
            ],
            parsed.vm_options
        );
        assert_eq!(
            vec![
                OsString::from("-d"),
                OsString::from("out"),
                OsString::from("Hello.java"),
            ],
            parsed.tool_arguments
        );
        Ok(())
    }

    #[test]
    fn test_split_vm_options_bare_j_errors() {
        let error = split_vm_options(&["-J", "--version"]).expect_err("bare -J must fail");
        assert!(matches!(error, JavadocError::InvalidVmOption(_)));
        assert_eq!(1, error.exit_code());
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts applied VM options"
    )]
    fn test_apply_vm_options_properties_and_flags() -> Result<(), JavadocError> {
        let vm_options = vec![
            "-Dfoo=bar".to_string(),
            "-Dflag".to_string(),
            "-Xmx256m".to_string(),
            "-Xms64m".to_string(),
            "-Xss2m".to_string(),
            "-Xint".to_string(),
            "-Xbatch".to_string(),
            "-Xverify:none".to_string(),
            "--enable-preview".to_string(),
            "--finalization=disabled".to_string(),
            "--add-exports=java.base/java.lang=ALL-UNNAMED,my.mod".to_string(),
            "--add-opens".to_string(),
            "java.base/java.util=ALL-UNNAMED".to_string(),
            "--add-reads=my.mod=java.sql".to_string(),
            "--add-modules=java.sql,java.xml".to_string(),
            "--limit-modules=java.base".to_string(),
            "--patch-module=java.base=/tmp/patch".to_string(),
            "--module-path=/tmp/mods".to_string(),
            "--upgrade-module-path=/tmp/upgrade".to_string(),
            "-XX:+UseG1GC".to_string(),
        ];

        let config = apply_vm_options(ConfigurationBuilder::new(), &vm_options)?.build()?;

        assert_eq!(
            Some(&"bar".to_string()),
            config.system_properties().get("foo")
        );
        assert_eq!(Some(&String::new()), config.system_properties().get("flag"));
        assert!(config.interpreted());
        assert!(!config.batch_compilation());
        assert_eq!(VerifyMode::None, config.verify_mode());
        assert!(config.preview_features());
        assert!(!config.finalization_enabled());
        assert!(config.garbage_collector().is_some());
        assert_eq!(2, config.add_exports().len());
        assert_eq!(1, config.add_opens().len());
        assert_eq!(1, config.add_reads().len());
        assert_eq!(2, config.add_modules().len());
        assert!(config.limit_modules().contains("java.base"));
        assert_eq!(1, config.patch_modules().len());
        assert_eq!(1, config.module_path().len());
        assert_eq!(1, config.upgrade_module_path().len());
        Ok(())
    }

    #[test]
    #[expect(
        clippy::panic_in_result_fn,
        reason = "unit test asserts additional VM option modes and module flags"
    )]
    fn test_apply_vm_options_verify_finalization_and_short_module_path() -> Result<(), JavadocError>
    {
        let remote = apply_vm_options(
            ConfigurationBuilder::new(),
            &[
                "-Xverify:remote".to_string(),
                "--finalization=enabled".to_string(),
                "-p".to_string(),
                "/tmp/mods-short".to_string(),
                "-p=/tmp/mods-eq".to_string(),
                "--add-exports-extra".to_string(),
                "-print".to_string(),
            ],
        )?
        .build()?;
        assert_eq!(VerifyMode::Remote, remote.verify_mode());
        assert!(remote.finalization_enabled());
        assert_eq!(2, remote.module_path().len());

        let all = apply_vm_options(ConfigurationBuilder::new(), &["-Xverify:all".to_string()])?
            .build()?;
        assert_eq!(VerifyMode::All, all.verify_mode());

        let noverify =
            apply_vm_options(ConfigurationBuilder::new(), &["-noverify".to_string()])?.build()?;
        assert_eq!(VerifyMode::None, noverify.verify_mode());
        Ok(())
    }

    #[test]
    fn test_apply_vm_options_invalid_values() {
        for invalid in [
            vec!["-D=value".to_string()],
            vec!["-Xmxinvalid".to_string()],
            vec!["-Xmx0m".to_string()],
            vec!["-Xmsbad".to_string()],
            vec!["-Xssbad".to_string()],
            vec!["--finalization=maybe".to_string()],
            vec!["--add-exports=invalid".to_string()],
            vec!["--add-exports=java.base=ALL-UNNAMED".to_string()],
            vec!["--add-exports=/pkg=ALL-UNNAMED".to_string()],
            vec!["--add-exports=mod/=ALL-UNNAMED".to_string()],
            vec!["--add-exports=mod/pkg=".to_string()],
            vec!["--add-exports=mod/pkg=,,,".to_string()],
            vec!["--add-exports".to_string()],
            vec!["--add-opens=invalid".to_string()],
            vec!["--add-opens=java.base=ALL-UNNAMED".to_string()],
            vec!["--add-opens=/pkg=ALL-UNNAMED".to_string()],
            vec!["--add-opens=mod/=ALL-UNNAMED".to_string()],
            vec!["--add-opens=mod/pkg=".to_string()],
            vec!["--add-opens=mod/pkg=,,,".to_string()],
            vec!["--add-opens".to_string()],
            vec!["--add-reads=invalid".to_string()],
            vec!["--add-reads==ALL-UNNAMED".to_string()],
            vec!["--add-reads=my.mod=".to_string()],
            vec!["--add-reads=my.mod=,,,".to_string()],
            vec!["--add-reads".to_string()],
            vec!["--patch-module=invalid".to_string()],
            vec!["--patch-module==/tmp/patch".to_string()],
            vec!["--patch-module=java.base=".to_string()],
            vec!["--patch-module".to_string()],
            vec!["-p".to_string()],
        ] {
            let result = apply_vm_options(ConfigurationBuilder::new(), &invalid);
            assert!(
                matches!(result, Err(JavadocError::InvalidVmOption(_))),
                "expected InvalidVmOption for {invalid:?}"
            );
        }
    }

    #[test]
    fn test_parse_memory_size() {
        assert_eq!(Some(1024), parse_memory_size("1024"));
        assert_eq!(Some(2048), parse_memory_size("2k"));
        assert_eq!(Some(2048), parse_memory_size("2K"));
        assert_eq!(Some(64 * 1024 * 1024), parse_memory_size("64m"));
        assert_eq!(Some(1024 * 1024 * 1024), parse_memory_size("1G"));
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            Some(1024usize * 1024 * 1024 * 1024),
            parse_memory_size("1t")
        );
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            Some(2usize * 1024 * 1024 * 1024 * 1024),
            parse_memory_size("2T")
        );
        assert_eq!(None, parse_memory_size("18446744073709551615t"));
        assert_eq!(None, parse_memory_size(""));
        assert_eq!(None, parse_memory_size("0"));
        assert_eq!(None, parse_memory_size("m"));
        assert_eq!(None, parse_memory_size("12x"));
    }
}
