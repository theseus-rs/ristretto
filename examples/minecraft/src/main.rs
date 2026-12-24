//! Downloads and plays official Minecraft Java Edition (`1.21.11` by default) on an embedded
//! Ristretto JVM using Mojang's LWJGL 3 native libraries over JNI.
//!
//! ```text
//! cargo run --release -p minecraft
//! cargo run --release -p minecraft -- --version 1.21.11 --width 1280 --height 720
//! cargo run --release -p minecraft -- --login --msa-client-id <AZURE_CLIENT_ID>
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::print_stdout,
        clippy::print_stderr,
        reason = "Example binary prints download progress, auth instructions, and launcher diagnostics"
    )
)]
#![cfg_attr(
    all(test, not(target_family = "wasm")),
    expect(
        clippy::panic_in_result_fn,
        reason = "Unit and integration tests use assertions inside Result-returning test functions"
    )
)]

#[cfg(not(target_family = "wasm"))]
mod auth;
#[cfg(not(target_family = "wasm"))]
mod download;
#[cfg(not(target_family = "wasm"))]
mod launcher;
#[cfg(not(target_family = "wasm"))]
mod manifest;
#[cfg(not(target_family = "wasm"))]
mod mappings;
#[cfg(not(target_family = "wasm"))]
mod options;

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use options::{Options, ParseOutcome};

    let options = match Options::parse_env() {
        Ok(ParseOutcome::Help) => {
            println!("{}", Options::usage());
            return Ok(());
        }
        Ok(ParseOutcome::Logout { game_dir }) => {
            auth::clear_stored_auth(&game_dir)?;
            return Ok(());
        }
        Ok(ParseOutcome::Run(options)) => options,
        Err(err) => {
            eprintln!("error: {err}\n\n{}", Options::usage());
            return Err(err.into());
        }
    };

    // Execute the Tokio `block_on` root future directly on OS thread 0 (bypassing
    // `ristretto_vm::run_with_gui`) so GLFW/Cocoa owns the macOS first thread cleanly, with an
    // 8 MiB worker thread stack size matching the embedded JVM's stack budget.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()?;
    runtime.block_on(run_app(options))
}

#[cfg(not(target_family = "wasm"))]
async fn run_app(
    options: options::Options,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let client = download::build_http_client()?;

    if options.download_only {
        let prepared =
            download::prepare_game_files(&client, &options.game_dir, &options.version, false)
                .await?;
        println!(
            "[done] Minecraft {} is downloaded and verified at {} ({} classpath JARs).",
            prepared.details.id,
            prepared.game_dir.display(),
            prepared.classpath_jars.len()
        );
        return Ok(());
    }

    let session = auth::resolve_session(&client, &options).await?;
    let prepared = download::prepare_game_files(
        &client,
        &options.game_dir,
        &options.version,
        options.offline,
    )
    .await?;

    let (vm, game_args) = launcher::create_minecraft_vm(&prepared, &options, &session).await?;
    if let Ok(raw_timeout) = std::env::var("RISTRETTO_MC_STOP_ON_TITLE_SCREEN_SECS")
        && !raw_timeout.trim().is_empty()
    {
        let timeout_secs: u64 = raw_timeout
            .trim()
            .parse()
            .map_err(|err| format!("invalid RISTRETTO_MC_STOP_ON_TITLE_SCREEN_SECS: {err}"))?;
        let symbols = if let Some(mappings_path) = download::ensure_client_mappings(
            &client,
            &options.game_dir,
            &prepared.details,
            options.offline,
        )
        .await?
        {
            let raw = std::fs::read_to_string(&mappings_path)
                .map_err(|err| format!("failed to read {}: {err}", mappings_path.display()))?;
            mappings::MinecraftClientSymbols::parse_proguard(&raw)?
        } else {
            mappings::MinecraftClientSymbols::unobfuscated()
        };
        launcher::run_minecraft_until_title_screen(
            &vm,
            &prepared.game_dir,
            &game_args,
            symbols,
            std::time::Duration::from_secs(timeout_secs),
        )
        .await?;
        return Ok(());
    }
    launcher::run_minecraft(&vm, &game_args).await?;
    Ok(())
}
