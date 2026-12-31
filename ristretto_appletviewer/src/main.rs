//! Ristretto `appletviewer` CLI entry point.

#![forbid(unsafe_code)]
// Nightly build-std targets need more depth to resolve the VM thread and frame bounds.
#![recursion_limit = "256"]
#![expect(
    clippy::print_stdout,
    reason = "CLI prints help, version, and diagnostics"
)]

use ristretto_appletviewer::{AppletDescriptor, AppletLaunchOptions, AppletViewer, Result};
use ristretto_types::DisplayBackend;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() -> Result<()> {
    #[cfg(all(not(target_family = "wasm"), feature = "gui"))]
    {
        ristretto_vm::run_with_gui(|backend| launch(Some(backend)))
    }
    #[cfg(not(all(not(target_family = "wasm"), feature = "gui")))]
    {
        launch(None)
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    not(target_os = "dragonfly"),
    not(any(target_arch = "mips", target_arch = "mips64"))
))]
#[tokio::main]
async fn launch(display_backend: Option<Arc<dyn DisplayBackend>>) -> Result<()> {
    run_cli(display_backend).await
}

#[cfg(any(
    target_family = "wasm",
    target_endian = "big",
    target_os = "dragonfly",
    target_arch = "mips",
    target_arch = "mips64"
))]
#[tokio::main(flavor = "current_thread")]
async fn launch(display_backend: Option<Arc<dyn DisplayBackend>>) -> Result<()> {
    run_cli(display_backend).await
}

struct ParsedArgs {
    targets: Vec<String>,
    direct_class: Option<String>,
    width: u32,
    height: u32,
}

fn split_class_paths(value: &str) -> Vec<PathBuf> {
    #[cfg(target_family = "wasm")]
    {
        value
            .split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    }
    #[cfg(not(target_family = "wasm"))]
    {
        std::env::split_paths(value).collect()
    }
}

fn parse_cli_args(args: &[String], options: &mut AppletLaunchOptions) -> ParsedArgs {
    let mut parsed = ParsedArgs {
        targets: Vec::new(),
        direct_class: None,
        width: 640,
        height: 480,
    };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-Xtrustall" | "--no-sandbox" => options.no_sandbox = true,
            "--allow-network" => options.allow_codebase_network = true,
            "-encoding" => {
                let _ = iter.next();
            }
            "--java-version" | "-java-version" => {
                if let Some(v) = iter.next() {
                    options.java_version = Some(v.clone());
                }
            }
            "--class" | "-class" => {
                if let Some(c) = iter.next() {
                    parsed.direct_class = Some(c.clone());
                }
            }
            "--width" => {
                if let Some(w) = iter.next().and_then(|s| s.parse::<u32>().ok()) {
                    parsed.width = w;
                }
            }
            "--height" => {
                if let Some(h) = iter.next().and_then(|s| s.parse::<u32>().ok()) {
                    parsed.height = h;
                }
            }
            "-cp" | "-classpath" | "--class-path" => {
                if let Some(cp) = iter.next() {
                    options.extra_class_path.extend(split_class_paths(cp));
                }
            }
            other => {
                if let Some(kv) = other
                    .strip_prefix("-J-D")
                    .or_else(|| other.strip_prefix("-D"))
                {
                    if let Some((k, v)) = kv.split_once('=') {
                        options
                            .system_properties
                            .insert(k.to_string(), v.to_string());
                    }
                } else if !other.starts_with("-J") && other != "-debug" {
                    parsed.targets.push(other.to_string());
                }
            }
        }
    }
    parsed
}

async fn run_cli(display_backend: Option<Arc<dyn DisplayBackend>>) -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_cli_with_args(&args, display_backend).await
}

async fn run_cli_with_args(
    args: &[String],
    display_backend: Option<Arc<dyn DisplayBackend>>,
) -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();

    if args.is_empty()
        || args
            .iter()
            .any(|a| a == "-h" || a == "-help" || a == "--help")
    {
        print_usage();
        return Ok(());
    }
    if args.iter().any(|a| a == "-version" || a == "--version") {
        println!("appletviewer {VERSION} (Ristretto JVM)");
        return Ok(());
    }

    let mut options = AppletLaunchOptions {
        exit_on_last_close: true,
        display_backend,
        ..AppletLaunchOptions::default()
    };
    let parsed = parse_cli_args(args, &mut options);

    let viewer = if let Some(cls) = parsed.direct_class {
        let desc = AppletDescriptor::for_class(cls, parsed.width, parsed.height);
        AppletViewer::launch_descriptors(&[desc], options).await?
    } else if let Some(first) = parsed.targets.first() {
        let path = PathBuf::from(first);
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("class"))
        {
            let cls = path
                .file_stem()
                .map_or_default(|s| s.to_string_lossy().into_owned());
            if let Some(parent) = path.parent() {
                options.extra_class_path.push(parent.to_path_buf());
            }
            let desc = AppletDescriptor::for_class(cls, parsed.width, parsed.height);
            AppletViewer::launch_descriptors(&[desc], options).await?
        } else {
            AppletViewer::launch_html_file(&path, options).await?
        }
    } else {
        print_usage();
        return Ok(());
    };

    // Keep the process alive while applet windows remain open.
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if viewer.frames().is_empty() {
            break;
        }
    }
    Ok(())
}

fn print_usage() {
    println!(
        "Usage: appletviewer [options] <url-or-html-file>\n\
         \n\
         Options:\n\
         \x20 -J<flag>              Pass flag to the JVM (e.g. -J-Dkey=value)\n\
         \x20 -cp <classpath>       Add classpath directories or JARs\n\
         \x20 --class <name>        Launch an Applet class directly without HTML\n\
         \x20 --width <px>          Initial applet width for --class (default 640)\n\
         \x20 --height <px>         Initial applet height for --class (default 480)\n\
         \x20 --java-version <ver>  Select JDK version (8, 11, 17, 21, 25)\n\
         \x20 -Xtrustall            Disable sandbox restrictions\n\
         \x20 --no-sandbox          Alias for -Xtrustall\n\
         \x20 -version              Print version and exit\n\
         \x20 -help                 Print this help message"
    );
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;

    fn to_args(slice: &[&str]) -> Vec<String> {
        slice.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parse_cli_args_handles_all_options() {
        let mut opts = AppletLaunchOptions::default();
        let args = to_args(&[
            "-Xtrustall",
            "--allow-network",
            "-encoding",
            "UTF-8",
            "--java-version",
            "25",
            "--class",
            "DemoApplet",
            "--width",
            "800",
            "--height",
            "600",
            "-cp",
            "/tmp/a",
            "-J-Dfoo=bar",
            "-Dbaz=qux",
            "-J-Xmx128m",
            "-debug",
            "page.html",
        ]);
        let parsed = parse_cli_args(&args, &mut opts);
        assert!(opts.no_sandbox);
        assert!(opts.allow_codebase_network);
        assert_eq!(opts.java_version.as_deref(), Some("25"));
        assert_eq!(parsed.direct_class.as_deref(), Some("DemoApplet"));
        assert_eq!(parsed.width, 800);
        assert_eq!(parsed.height, 600);
        assert_eq!(opts.extra_class_path, vec![PathBuf::from("/tmp/a")]);
        assert_eq!(
            opts.system_properties.get("foo").map(String::as_str),
            Some("bar")
        );
        assert_eq!(
            opts.system_properties.get("baz").map(String::as_str),
            Some("qux")
        );
        assert_eq!(parsed.targets, vec!["page.html"]);
    }

    #[test]
    fn parse_cli_args_aliases_and_invalid_dimensions() {
        let mut opts = AppletLaunchOptions::default();
        let args = to_args(&[
            "--no-sandbox",
            "-java-version",
            "21",
            "-class",
            "AltApplet",
            "--width",
            "notanumber",
            "--height",
            "bad",
            "-classpath",
            "/tmp/b",
            "--class-path",
            "/tmp/c",
            "-Dnoequals",
        ]);
        let parsed = parse_cli_args(&args, &mut opts);
        assert!(opts.no_sandbox);
        assert_eq!(opts.java_version.as_deref(), Some("21"));
        assert_eq!(parsed.direct_class.as_deref(), Some("AltApplet"));
        assert_eq!(parsed.width, 640);
        assert_eq!(parsed.height, 480);
        assert_eq!(opts.extra_class_path.len(), 2);
        assert!(opts.system_properties.is_empty());
    }

    #[tokio::test]
    async fn run_cli_with_args_help_version_no_targets_and_errors() -> Result<()> {
        run_cli_with_args(&[], None).await?;
        run_cli_with_args(&to_args(&["-h"]), None).await?;
        run_cli_with_args(&to_args(&["--help"]), None).await?;
        run_cli_with_args(&to_args(&["-version"]), None).await?;
        run_cli_with_args(&to_args(&["--version"]), None).await?;
        // Flags only (no target, no --class) prints usage and returns Ok
        run_cli_with_args(&to_args(&["-Xtrustall"]), None).await?;

        // Nonexistent HTML file returns error
        let err = run_cli_with_args(&to_args(&["/nonexistent/applet.html"]), None).await;
        assert!(err.is_err());

        // Nonexistent .class path exercises .class branch
        let err_cls = run_cli_with_args(
            &to_args(&["--java-version", "25", "/nonexistent/MissingApplet.class"]),
            None,
        )
        .await;
        assert!(err_cls.is_err());

        // Direct --class with nonexistent class exercises direct_class branch
        let err_direct = run_cli_with_args(
            &to_args(&["--java-version", "25", "--class", "NonExistentApplet"]),
            None,
        )
        .await;
        assert!(err_direct.is_err());
        Ok(())
    }
}
