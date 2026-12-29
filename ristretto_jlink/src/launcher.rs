//! Runtime image launcher script generation (`--launcher <name>=<module>[/<main-class>]`).

use crate::error::{Error, Result};
use crate::options::LauncherSpec;
use crate::resolver::ModuleGraph;
use std::fs;
use std::path::{Path, PathBuf};

/// Resolved launcher metadata ready for script generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedLauncher {
    /// Launcher command name (filename under `$OUTPUT/bin/`).
    pub name: String,
    /// Resolved target module name.
    pub module: String,
    /// Resolved fully qualified main class name.
    pub main_class: String,
}

impl ResolvedLauncher {
    /// Resolve a [`LauncherSpec`] against a resolved [`ModuleGraph`], reading `ModuleMainClass`
    /// from `module-info.class` when `/<main-class>` is omitted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LauncherModuleNotResolved`] if `spec.module` is not in `graph`, or
    /// [`Error::MissingMainClass`] if no main class was given and the module lacks
    /// `ModuleMainClass`.
    pub fn resolve(spec: &LauncherSpec, graph: &ModuleGraph) -> Result<Self> {
        let Some(source) = graph.get(&spec.module) else {
            return Err(Error::LauncherModuleNotResolved {
                launcher: spec.name.clone(),
                module: spec.module.clone(),
            });
        };

        let main_class =
            match &spec.main_class {
                Some(mc) => mc.clone(),
                None => source.description.main_class.clone().ok_or_else(|| {
                    Error::MissingMainClass {
                        module: spec.module.clone(),
                    }
                })?,
            };

        Ok(Self {
            name: spec.name.clone(),
            module: spec.module.clone(),
            main_class,
        })
    }
}

/// Format an `OpenJDK`-compatible POSIX shell launcher script.
#[must_use]
pub fn format_unix_launcher(launcher: &ResolvedLauncher, vm_options: &[String]) -> String {
    let quoted_opts = format_unix_vm_options(vm_options);
    format!(
        "#!/bin/sh\n\
         JLINK_VM_OPTIONS={quoted_opts}\n\
         DIR=`dirname \"$0\"`\n\
         \"$DIR/java\" $JLINK_VM_OPTIONS -m {}/{} \"$@\"\n",
        launcher.module, launcher.main_class
    )
}

/// Format an `OpenJDK`-compatible Windows batch (`.bat`) launcher script.
#[must_use]
pub fn format_windows_launcher(launcher: &ResolvedLauncher, vm_options: &[String]) -> String {
    let opts = vm_options
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "@echo off\r\n\
         set JLINK_VM_OPTIONS={opts}\r\n\
         set DIR=%~dp0\r\n\
         \"%DIR%\\java\" %JLINK_VM_OPTIONS% -m {}/{} %*\r\n",
        launcher.module, launcher.main_class
    )
}

/// Write a launcher script to `$OUTPUT/bin/<name>` (or `<name>.bat` on Windows) and mark it
/// executable (`0o755`) on Unix platforms.
///
/// # Errors
///
/// Returns [`Error::Io`] if creating the `bin/` directory, writing the script, or setting
/// executable permissions fails.
pub fn write_launcher_script(
    output_dir: &Path,
    launcher: &ResolvedLauncher,
    vm_options: &[String],
    windows_target: bool,
) -> Result<PathBuf> {
    let bin_dir = output_dir.join("bin");
    fs::create_dir_all(&bin_dir)?;

    if windows_target {
        let file_name = if Path::new(&launcher.name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bat"))
        {
            launcher.name.clone()
        } else {
            format!("{}.bat", launcher.name)
        };
        let path = bin_dir.join(file_name);
        let content = format_windows_launcher(launcher, vm_options);
        fs::write(&path, content)?;
        Ok(path)
    } else {
        let path = bin_dir.join(&launcher.name);
        let content = format_unix_launcher(launcher, vm_options);
        fs::write(&path, content)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }

        Ok(path)
    }
}

fn format_unix_vm_options(vm_options: &[String]) -> String {
    let joined: Vec<&str> = vm_options
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if joined.is_empty() {
        return String::new();
    }
    let raw = joined.join(" ");
    let mut escaped = String::with_capacity(raw.len() + 2);
    escaped.push('"');
    for ch in raw.chars() {
        if matches!(ch, '"' | '\\' | '$' | '`') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped.push('"');
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unix_launcher_without_and_with_options() {
        let launcher = ResolvedLauncher {
            name: "hello".to_string(),
            module: "demo.app".to_string(),
            main_class: "demo.app.Main".to_string(),
        };

        let plain = format_unix_launcher(&launcher, &[]);
        assert!(plain.starts_with("#!/bin/sh\n"));
        assert!(plain.contains("JLINK_VM_OPTIONS=\n"));
        assert!(plain.contains("-m demo.app/demo.app.Main \"$@\""));

        let with_opts = format_unix_launcher(
            &launcher,
            &["-Xmx128m".to_string(), "-Dfoo=\"bar\"".to_string()],
        );
        assert!(with_opts.contains("JLINK_VM_OPTIONS=\"-Xmx128m -Dfoo=\\\"bar\\\"\"\n"));
    }

    #[test]
    fn test_windows_launcher_format() {
        let launcher = ResolvedLauncher {
            name: "hello".to_string(),
            module: "demo.app".to_string(),
            main_class: "demo.app.Main".to_string(),
        };
        let bat = format_windows_launcher(&launcher, &["-Xmx64m".to_string()]);
        assert!(bat.starts_with("@echo off\r\n"));
        assert!(bat.contains("set JLINK_VM_OPTIONS=-Xmx64m\r\n"));
        assert!(bat.contains("-m demo.app/demo.app.Main %*\r\n"));
    }

    #[test]
    fn test_write_launcher_script_windows_and_unix() -> Result<()> {
        #[cfg(target_family = "wasm")]
        let dir = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(target_family = "wasm"))]
        let dir = tempfile::tempdir()?;

        let plain_win = ResolvedLauncher {
            name: "hello".to_string(),
            module: "demo.app".to_string(),
            main_class: "demo.app.Main".to_string(),
        };
        let bat_path =
            write_launcher_script(dir.path(), &plain_win, &["-Xmx64m".to_string()], true)?;
        assert_eq!(bat_path, dir.path().join("bin/hello.bat"));
        let bat_content = fs::read_to_string(&bat_path)?;
        assert!(bat_content.contains("set JLINK_VM_OPTIONS=-Xmx64m\r\n"));
        assert!(bat_content.contains("-m demo.app/demo.app.Main %*\r\n"));

        let existing_ext_win = ResolvedLauncher {
            name: "RunApp.BAT".to_string(),
            module: "demo.app".to_string(),
            main_class: "demo.app.Main".to_string(),
        };
        let bat_existing = write_launcher_script(dir.path(), &existing_ext_win, &[], true)?;
        assert_eq!(bat_existing, dir.path().join("bin/RunApp.BAT"));
        assert!(fs::read_to_string(&bat_existing)?.contains("set JLINK_VM_OPTIONS=\r\n"));

        let unix_launcher = ResolvedLauncher {
            name: "unixapp".to_string(),
            module: "demo.app".to_string(),
            main_class: "demo.app.Main".to_string(),
        };
        let unix_path = write_launcher_script(
            dir.path(),
            &unix_launcher,
            &["   ".to_string(), r"-Dval=$HOME`id`\x".to_string()],
            false,
        )?;
        assert_eq!(unix_path, dir.path().join("bin/unixapp"));
        let unix_content = fs::read_to_string(&unix_path)?;
        assert!(unix_content.contains(r#"JLINK_VM_OPTIONS="-Dval=\$HOME\`id\`\\x""#));
        Ok(())
    }
}
