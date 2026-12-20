//! Ristretto `javaws` (Java Web Start) CLI entry point.

#![forbid(unsafe_code)]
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
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();

    let args: Vec<String> = std::env::args().skip(1).collect();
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
    let parsed = parse_cli_args(&args, &mut options);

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
    println!(
        "\nSecurity Warning: `{}` requests unrestricted (<all-permissions/>) access.",
        req.title
    );
    if let Some(vendor) = &req.vendor {
        println!("  Vendor:   {vendor}");
    }
    if let Some(cb) = &req.codebase {
        println!("  Codebase: {cb}");
    }
    println!(
        "  JAR Signature Verified: {}",
        if req.jars_verified { "YES" } else { "NO" }
    );
    print!("Allow this application to run outside the sandbox? [y/N]: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok()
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
