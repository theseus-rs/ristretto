//! Ristretto `javaws` (Java Web Start) CLI entry point.

#![forbid(unsafe_code)]
// Nightly build-std targets need more depth to resolve the VM thread and frame bounds.
#![recursion_limit = "256"]
#![expect(
    clippy::print_stdout,
    reason = "CLI prints help, trust prompts, and version diagnostics"
)]

use ristretto_javaws::{
    JavaWebStart, JavaWsLaunchOptions, JavaWsSession, JnlpCache, Result, TrustRequest,
};
use ristretto_types::DisplayBackend;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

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
    clear_cache: bool,
    target: Option<String>,
}

fn parse_cli_args(args: &[String], options: &mut JavaWsLaunchOptions) -> ParsedArgs {
    let mut clear_cache = false;
    let mut target: Option<String> = None;
    let mut iter = args.iter();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-offline" => options.offline = true,
            "-Xnosplash" => options.no_splash = true,
            "-Xclearcache" | "-uninstall" => clear_cache = true,
            "-Xtrustall" | "--no-sandbox" => options.trust_all = true,
            "--allow-remote" => options.allow_remote_fetch = true,
            "-wait" | "-verbose" | "-viewer" => {}
            "-codebase" => {
                if let Some(cb) = iter.next() {
                    options.codebase_override = Some(cb.clone());
                }
            }
            "--java-version" | "-java-version" => {
                if let Some(v) = iter.next() {
                    options.java_version = Some(v.clone());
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
                } else if !other.starts_with("-J") && target.is_none() {
                    target = Some(other.to_string());
                }
            }
        }
    }

    ParsedArgs {
        clear_cache,
        target,
    }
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
        println!("javaws {VERSION} (Ristretto JVM)");
        return Ok(());
    }

    let mut options = JavaWsLaunchOptions {
        trust_prompt: Some(Arc::new(interactive_cli_trust_prompt)),
        display_backend,
        ..JavaWsLaunchOptions::default()
    };
    let parsed = parse_cli_args(args, &mut options);

    if parsed.clear_cache {
        let root = options
            .cache_dir
            .clone()
            .unwrap_or_else(JnlpCache::default_root);
        JnlpCache::new(root, true, false).clear()?;
        println!("Cleared Ristretto JNLP cache.");
        if parsed.target.is_none() {
            return Ok(());
        }
    }

    let Some(jnlp_target) = parsed.target else {
        print_usage();
        return Ok(());
    };

    let session = JavaWebStart::launch_file(&PathBuf::from(jnlp_target), options).await?;
    if matches!(
        session,
        JavaWsSession::Application { .. } | JavaWsSession::Applet { .. }
    ) {
        // Keep main alive while non-daemon GUI threads run.
        std::future::pending::<()>().await;
    }
    Ok(())
}

fn interactive_cli_trust_prompt(req: &TrustRequest) -> bool {
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = std::io::stdout();
    interactive_cli_trust_prompt_io(req, &mut reader, &mut stdout)
}

fn interactive_cli_trust_prompt_io(
    req: &TrustRequest,
    reader: &mut dyn std::io::BufRead,
    writer: &mut dyn Write,
) -> bool {
    let _ = writeln!(
        writer,
        "\nSecurity Warning: `{}` requests unrestricted (<all-permissions/>) access.",
        req.title
    );
    if let Some(vendor) = &req.vendor {
        let _ = writeln!(writer, "  Vendor:   {vendor}");
    }
    if let Some(cb) = &req.codebase {
        let _ = writeln!(writer, "  Codebase: {cb}");
    }
    let _ = writeln!(
        writer,
        "  JAR Signature Verified: {}",
        if req.jars_verified { "YES" } else { "NO" }
    );
    let _ = write!(
        writer,
        "Allow this application to run outside the sandbox? [y/N]: "
    );
    let _ = writer.flush();
    let mut line = String::new();
    reader.read_line(&mut line).is_ok()
        && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn print_usage() {
    println!(
        "Usage: javaws [options] <jnlp-file-or-url>\n\
         \n\
         Options:\n\
         \x20 -offline              Run in offline mode using cached resources only\n\
         \x20 -Xnosplash            Do not display the initial splash screen\n\
         \x20 -Xclearcache          Clear the local JNLP cache\n\
         \x20 -Xtrustall            Trust all applications (disable sandbox/prompts)\n\
         \x20 --no-sandbox          Alias for -Xtrustall\n\
         \x20 --allow-remote        Permit remote HTTP/HTTPS downloads\n\
         \x20 -codebase <url>       Override the JNLP codebase attribute\n\
         \x20 --java-version <ver>  Select JDK version (8, 11, 17, 21, 25)\n\
         \x20 -J<flag>              Pass flag to the JVM\n\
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
    fn parse_cli_args_handles_all_flags() {
        let mut opts = JavaWsLaunchOptions::default();
        let args = to_args(&[
            "-offline",
            "-Xnosplash",
            "-Xclearcache",
            "-Xtrustall",
            "--allow-remote",
            "-wait",
            "-verbose",
            "-viewer",
            "-codebase",
            "https://example.org/",
            "--java-version",
            "25",
            "-J-Da=1",
            "-Db=2",
            "-J-Xmx256m",
            "app.jnlp",
            "ignored.jnlp",
        ]);
        let parsed = parse_cli_args(&args, &mut opts);
        assert!(opts.offline);
        assert!(opts.no_splash);
        assert!(parsed.clear_cache);
        assert!(opts.trust_all);
        assert!(opts.allow_remote_fetch);
        assert_eq!(
            opts.codebase_override.as_deref(),
            Some("https://example.org/")
        );
        assert_eq!(opts.java_version.as_deref(), Some("25"));
        assert_eq!(
            opts.system_properties.get("a").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            opts.system_properties.get("b").map(String::as_str),
            Some("2")
        );
        assert_eq!(parsed.target.as_deref(), Some("app.jnlp"));

        let mut opts2 = JavaWsLaunchOptions::default();
        let parsed2 = parse_cli_args(
            &to_args(&[
                "-uninstall",
                "--no-sandbox",
                "-java-version",
                "21",
                "-Dnoeq",
            ]),
            &mut opts2,
        );
        assert!(parsed2.clear_cache);
        assert!(opts2.trust_all);
        assert_eq!(opts2.java_version.as_deref(), Some("21"));
        assert!(opts2.system_properties.is_empty());
        assert!(parsed2.target.is_none());

        // Trailing -codebase / --java-version without a following argument do not panic.
        let mut opts3 = JavaWsLaunchOptions::default();
        let parsed3 = parse_cli_args(&to_args(&["-codebase"]), &mut opts3);
        assert!(opts3.codebase_override.is_none());
        assert!(parsed3.target.is_none());
        let mut opts4 = JavaWsLaunchOptions::default();
        let parsed4 = parse_cli_args(&to_args(&["--java-version"]), &mut opts4);
        assert!(opts4.java_version.is_none());
        assert!(parsed4.target.is_none());
    }

    #[test]
    fn interactive_trust_prompt_io_handles_yes_and_no() {
        let req = TrustRequest {
            title: "Demo".to_string(),
            vendor: Some("Ristretto".to_string()),
            codebase: Some("https://example.org/".to_string()),
            jars_verified: true,
        };
        let mut out = Vec::new();
        let mut yes_in = std::io::Cursor::new(b"yes\n");
        assert!(interactive_cli_trust_prompt_io(&req, &mut yes_in, &mut out));
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Vendor:   Ristretto"));
        assert!(text.contains("Codebase: https://example.org/"));
        assert!(text.contains("YES"));

        let req_unverified = TrustRequest {
            title: "Untrusted".to_string(),
            vendor: None,
            codebase: None,
            jars_verified: false,
        };
        let mut out2 = Vec::new();
        let mut no_in = std::io::Cursor::new(b"n\n");
        assert!(!interactive_cli_trust_prompt_io(
            &req_unverified,
            &mut no_in,
            &mut out2
        ));
        assert!(String::from_utf8_lossy(&out2).contains("NO"));
    }

    #[tokio::test]
    async fn run_cli_with_args_covers_help_version_component_and_errors() -> Result<()> {
        run_cli_with_args(&[], None).await?;
        run_cli_with_args(&to_args(&["-help"]), None).await?;
        run_cli_with_args(&to_args(&["--version"]), None).await?;
        run_cli_with_args(&to_args(&["-Xnosplash"]), None).await?;

        #[cfg(not(target_family = "wasm"))]
        {
            let tmp = tempfile::tempdir()?;
            let comp_path = tmp.path().join("component.jnlp");
            std::fs::write(&comp_path, "<jnlp><component-desc/></jnlp>")?;
            run_cli_with_args(
                &to_args(&[
                    "-Xnosplash",
                    "--java-version",
                    "25",
                    &comp_path.to_string_lossy(),
                ]),
                None,
            )
            .await?;
        }

        let err = run_cli_with_args(&to_args(&["/nonexistent/app.jnlp"]), None).await;
        assert!(err.is_err());
        Ok(())
    }
}
