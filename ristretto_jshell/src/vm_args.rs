//! Parsing and application of `-J<vm-option>` flags for the `jshell` CLI.

use crate::JShellError;
use ristretto_vm::{ClassPath, ConfigurationBuilder, ModuleExport, ModuleOpens, ModuleRead};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Result of separating `-J<vm-option>` flags from `jshell` tool arguments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SplitCliArguments {
    /// VM options extracted from `-J<flag>` arguments (with the leading `-J` stripped).
    pub vm_options: Vec<String>,
    /// Remaining arguments forwarded to `JavaShellToolBuilder`.
    pub jshell_arguments: Vec<OsString>,
}

/// Separate `-J<flag>` VM options from regular `jshell` arguments.
///
/// Option scanning stops after a bare `--` separator so positional arguments beginning with `-J`
/// are preserved untouched.
///
/// # Errors
///
/// Returns [`JShellError::InvalidArguments`] if a bare `-J` option without a flag payload is
/// encountered.
pub fn split_cli_arguments<S: AsRef<OsStr>>(
    arguments: &[S],
) -> Result<SplitCliArguments, JShellError> {
    let mut split = SplitCliArguments::default();
    let mut after_double_dash = false;

    for argument in arguments {
        let os_arg = argument.as_ref();
        if after_double_dash {
            split.jshell_arguments.push(os_arg.to_os_string());
            continue;
        }
        if let Some(text) = os_arg.to_str() {
            if text == "--" {
                after_double_dash = true;
                split.jshell_arguments.push(os_arg.to_os_string());
                continue;
            }
            if let Some(flag) = text.strip_prefix("-J") {
                if flag.is_empty() {
                    return Err(JShellError::InvalidArguments(
                        "-J requires a runtime flag argument".to_string(),
                    ));
                }
                split.vm_options.push(flag.to_string());
                continue;
            }
        }
        split.jshell_arguments.push(os_arg.to_os_string());
    }

    Ok(split)
}

/// Apply extracted `-J<flag>` VM options to a [`ConfigurationBuilder`].
///
/// # Errors
///
/// Returns [`JShellError::InvalidArguments`] if an option requires a value that is missing or
/// malformed (such as `-D=value` or an invalid `--add-exports` specification).
pub fn apply_vm_options(
    mut builder: ConfigurationBuilder,
    vm_options: &[String],
) -> Result<ConfigurationBuilder, JShellError> {
    let mut index = 0usize;
    while let Some(option) = vm_options.get(index) {
        index += 1;
        if let Some(property) = option.strip_prefix("-D") {
            let (key, value) = property.split_once('=').unwrap_or((property, ""));
            if key.is_empty() {
                return Err(JShellError::InvalidArguments(format!(
                    "invalid system property option: {option}"
                )));
            }
            builder = builder.add_system_property(key, value);
        } else if option == "-Xint" {
            builder = builder.interpreted(true);
        } else if option == "-Xbatch" {
            builder = builder.batch_compilation(false);
        } else if option == "--enable-preview" {
            builder = builder.preview_features();
        } else if option == "-cp" || option == "-classpath" || option == "--class-path" {
            let value = next_option_value(vm_options, &mut index, option)?;
            builder = builder.class_path(parse_class_path(value));
        } else if let Some(value) = option.strip_prefix("--class-path=") {
            builder = builder.class_path(parse_class_path(value));
        } else if option == "-p" || option == "--module-path" {
            let value = next_option_value(vm_options, &mut index, option)?;
            for path in split_path_list(value) {
                builder = builder.add_module_path(path);
            }
        } else if let Some(value) = option.strip_prefix("--module-path=") {
            for path in split_path_list(value) {
                builder = builder.add_module_path(path);
            }
        } else if option == "--add-modules" {
            let value = next_option_value(vm_options, &mut index, option)?;
            for module in value.split(',').filter(|item| !item.is_empty()) {
                builder = builder.add_module(module);
            }
        } else if let Some(value) = option.strip_prefix("--add-modules=") {
            for module in value.split(',').filter(|item| !item.is_empty()) {
                builder = builder.add_module(module);
            }
        } else if option == "--add-exports" {
            let value = next_option_value(vm_options, &mut index, option)?;
            for export in parse_module_exports(value)? {
                builder = builder.add_export(export);
            }
        } else if let Some(value) = option.strip_prefix("--add-exports=") {
            for export in parse_module_exports(value)? {
                builder = builder.add_export(export);
            }
        } else if option == "--add-opens" {
            let value = next_option_value(vm_options, &mut index, option)?;
            for opens in parse_module_opens(value)? {
                builder = builder.add_opens(opens);
            }
        } else if let Some(value) = option.strip_prefix("--add-opens=") {
            for opens in parse_module_opens(value)? {
                builder = builder.add_opens(opens);
            }
        } else if option == "--add-reads" {
            let value = next_option_value(vm_options, &mut index, option)?;
            for read in parse_module_reads(value)? {
                builder = builder.add_read(read);
            }
        } else if let Some(value) = option.strip_prefix("--add-reads=") {
            for read in parse_module_reads(value)? {
                builder = builder.add_read(read);
            }
        } else if !option.starts_with('-') {
            return Err(JShellError::InvalidArguments(format!(
                "invalid VM option: {option}"
            )));
        }
        // Standard HotSpot tuning flags such as `-Xmx`, `-Xms`, `-Xss`, `-XX:...`, and
        // `--enable-native-access=...` are accepted without failing VM startup.
    }
    Ok(builder)
}

fn next_option_value<'a>(
    vm_options: &'a [String],
    index: &mut usize,
    option: &str,
) -> Result<&'a str, JShellError> {
    let Some(value) = vm_options.get(*index) else {
        return Err(JShellError::InvalidArguments(format!(
            "missing value for VM option: {option}"
        )));
    };
    *index += 1;
    Ok(value.as_str())
}

fn split_path_list(value: &str) -> Vec<PathBuf> {
    #[cfg(target_os = "wasi")]
    {
        value.split(':').map(PathBuf::from).collect()
    }
    #[cfg(not(target_os = "wasi"))]
    {
        std::env::split_paths(value).collect()
    }
}

fn parse_class_path(value: &str) -> ClassPath {
    let entries = split_path_list(value);
    ClassPath::from(&entries)
}

fn parse_module_package_targets<'a>(
    spec: &'a str,
    flag: &str,
) -> Result<(&'a str, &'a str, Vec<&'a str>), JShellError> {
    let Some((source_pkg, targets_str)) = spec.split_once('=') else {
        return Err(JShellError::InvalidArguments(format!(
            "invalid {flag} directive (expected <module>/<package>=<target>): {spec}"
        )));
    };
    let Some((source, package)) = source_pkg.split_once('/') else {
        return Err(JShellError::InvalidArguments(format!(
            "invalid {flag} directive (expected <module>/<package>=<target>): {spec}"
        )));
    };
    let targets: Vec<&str> = targets_str
        .split(',')
        .filter(|target| !target.is_empty())
        .collect();
    if source.is_empty() || package.is_empty() || targets.is_empty() {
        return Err(JShellError::InvalidArguments(format!(
            "invalid {flag} directive: {spec}"
        )));
    }
    Ok((source, package, targets))
}

fn parse_module_exports(spec: &str) -> Result<Vec<ModuleExport>, JShellError> {
    let (source, package, targets) = parse_module_package_targets(spec, "--add-exports")?;
    Ok(targets
        .into_iter()
        .map(|target| ModuleExport::new(source, package, target))
        .collect())
}

fn parse_module_opens(spec: &str) -> Result<Vec<ModuleOpens>, JShellError> {
    let (source, package, targets) = parse_module_package_targets(spec, "--add-opens")?;
    Ok(targets
        .into_iter()
        .map(|target| ModuleOpens::new(source, package, target))
        .collect())
}

fn parse_module_reads(spec: &str) -> Result<Vec<ModuleRead>, JShellError> {
    let Some((source, targets_str)) = spec.split_once('=') else {
        return Err(JShellError::InvalidArguments(format!(
            "invalid --add-reads directive (expected <module>=<target>): {spec}"
        )));
    };
    let targets: Vec<&str> = targets_str
        .split(',')
        .filter(|target| !target.is_empty())
        .collect();
    if source.is_empty() || targets.is_empty() {
        return Err(JShellError::InvalidArguments(format!(
            "invalid --add-reads directive: {spec}"
        )));
    }
    Ok(targets
        .into_iter()
        .map(|target| ModuleRead::new(source, target))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_extracts_dash_j_options_and_preserves_order() {
        let split = split_cli_arguments(&[
            "-J-Dfoo=bar",
            "-q",
            "-J-Xint",
            "--no-startup",
            "--",
            "-J-not-a-vm-flag",
        ])
        .expect("split args");
        assert_eq!(vec!["-Dfoo=bar", "-Xint"], split.vm_options);
        assert_eq!(
            vec![
                OsString::from("-q"),
                OsString::from("--no-startup"),
                OsString::from("--"),
                OsString::from("-J-not-a-vm-flag"),
            ],
            split.jshell_arguments
        );
    }

    #[test]
    fn split_rejects_bare_dash_j() {
        let error = split_cli_arguments(&["-J"]).expect_err("expected error");
        assert!(matches!(error, JShellError::InvalidArguments(_)));
    }

    #[test]
    fn apply_vm_options_configures_properties_and_modes() {
        let options = vec![
            "-Dalpha=1".to_string(),
            "-Dflag".to_string(),
            "-Xint".to_string(),
            "-Xbatch".to_string(),
            "--enable-preview".to_string(),
            "--add-modules=java.sql".to_string(),
            "--add-exports=java.base/sun.misc=ALL-UNNAMED".to_string(),
            "--add-opens=java.base/java.lang=ALL-UNNAMED".to_string(),
            "--add-reads=jdk.jshell=ALL-UNNAMED".to_string(),
            "-Xmx512m".to_string(),
        ];
        let config = apply_vm_options(ConfigurationBuilder::new(), &options)
            .expect("apply options")
            .build()
            .expect("build config");
        assert_eq!(
            Some("1"),
            config.system_properties().get("alpha").map(String::as_str)
        );
        assert_eq!(
            Some(""),
            config.system_properties().get("flag").map(String::as_str)
        );
        assert!(config.interpreted());
        assert!(!config.batch_compilation());
        assert!(config.preview_features());
    }

    #[test]
    fn apply_vm_options_rejects_malformed_directives() {
        for invalid in [
            vec!["-D=bad".to_string()],
            vec!["--add-exports=invalid".to_string()],
            vec!["--add-exports=java.base=ALL-UNNAMED".to_string()],
            vec!["--add-exports=/pkg=ALL-UNNAMED".to_string()],
            vec!["--add-exports=mod/=ALL-UNNAMED".to_string()],
            vec!["--add-exports=mod/pkg=".to_string()],
            vec!["--add-exports=mod/pkg=,,,".to_string()],
            vec!["--add-opens=invalid".to_string()],
            vec!["--add-opens=java.base=ALL-UNNAMED".to_string()],
            vec!["--add-opens=/pkg=ALL-UNNAMED".to_string()],
            vec!["--add-opens=mod/pkg=,,,".to_string()],
            vec!["--add-reads=invalid".to_string()],
            vec!["--add-reads==ALL-UNNAMED".to_string()],
            vec!["--add-reads=mod=".to_string()],
            vec!["--add-reads=mod=,,,".to_string()],
            vec!["-cp".to_string()],
            vec!["-classpath".to_string()],
            vec!["--class-path".to_string()],
            vec!["-p".to_string()],
            vec!["--module-path".to_string()],
            vec!["--add-modules".to_string()],
            vec!["--add-exports".to_string()],
            vec!["--add-opens".to_string()],
            vec!["--add-reads".to_string()],
            vec!["bare".to_string()],
        ] {
            let result = apply_vm_options(ConfigurationBuilder::new(), &invalid);
            assert!(
                matches!(result, Err(JShellError::InvalidArguments(_))),
                "expected InvalidArguments for {invalid:?}"
            );
        }
    }

    #[test]
    fn apply_vm_options_handles_classpath_and_separate_module_flags() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let class_path_pair = format!("a.jar{sep}b.jar");
        let module_path_pair = format!("mods1{sep}mods2");

        let options = vec![
            "-cp".to_string(),
            class_path_pair.clone(),
            "-classpath".to_string(),
            "c.jar".to_string(),
            "--class-path".to_string(),
            "d.jar".to_string(),
            format!("--class-path={class_path_pair}"),
            "-p".to_string(),
            module_path_pair,
            "--module-path".to_string(),
            "mods3".to_string(),
            "--module-path=mods4".to_string(),
            "--add-modules".to_string(),
            "java.sql,,java.xml".to_string(),
            "--add-exports".to_string(),
            "java.base/sun.misc=ALL-UNNAMED,my.mod".to_string(),
            "--add-opens".to_string(),
            "java.base/java.lang=ALL-UNNAMED".to_string(),
            "--add-reads".to_string(),
            "jdk.jshell=ALL-UNNAMED,my.mod".to_string(),
        ];

        let config = apply_vm_options(ConfigurationBuilder::new(), &options)
            .expect("apply options")
            .build()
            .expect("build config");
        assert_eq!(4, config.module_path().len());
        assert_eq!(2, config.add_modules().len());
        assert_eq!(2, config.add_exports().len());
        assert_eq!(1, config.add_opens().len());
        assert_eq!(2, config.add_reads().len());
    }

    #[cfg(unix)]
    #[test]
    fn split_preserves_non_utf8_arguments() {
        use std::os::unix::ffi::OsStringExt;

        let non_utf8 = OsString::from_vec(vec![0x66, 0x80, 0x67]);
        let split = split_cli_arguments(&[OsString::from("-J-Xint"), non_utf8.clone()])
            .expect("split args");
        assert_eq!(vec!["-Xint"], split.vm_options);
        assert_eq!(vec![non_utf8], split.jshell_arguments);
    }
}
