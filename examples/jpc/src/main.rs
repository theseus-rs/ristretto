//! Ristretto JPC x86 PC Emulator example (`FreeDOS` + Shareware DOOM v1.9).
//!
//! ```text
//! cargo run --release -p jpc           # Boot FreeDOS with C:\DOOM
//! cargo run --release -p jpc -- --doom # Boot FreeDOS and auto-launch Shareware DOOM v1.9
//! ```

#![forbid(unsafe_code)]

#[cfg(not(target_family = "wasm"))]
mod assets;
#[cfg(not(target_family = "wasm"))]
mod fat16;

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
fn main() -> ristretto_vm::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--headless-test") {
        launch_headless(&args)
    } else {
        ristretto_vm::run_with_gui(move |backend| launch_gui(backend, &args))
    }
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn launch_gui(
    display_backend: std::sync::Arc<dyn ristretto_types::DisplayBackend>,
    args: &[String],
) -> ristretto_vm::Result<()> {
    let _vm = start_jpc(Some(display_backend), args).await?;
    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn launch_headless(args: &[String]) -> ristretto_vm::Result<()> {
    let _vm = start_jpc(None, args).await?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
async fn start_jpc(
    display_backend: Option<std::sync::Arc<dyn ristretto_types::DisplayBackend>>,
    args: &[String],
) -> ristretto_vm::Result<std::sync::Arc<ristretto_vm::VM>> {
    use ristretto_vm::{ConfigurationBuilder, Error, VM};

    let (java_home, _, _) = ristretto_classloader::runtime::version_class_loader(
        ristretto_classloader::DEFAULT_JAVA_VERSION,
    )
    .await?;
    let jar_path = assets::ensure_jpc_doom_jar(&java_home)
        .await
        .map_err(Error::InternalError)?;

    let mut builder = ConfigurationBuilder::new()
        .java_home(java_home)
        .jar(jar_path);
    if let Some(backend) = display_backend {
        builder = builder.display_backend(backend);
    } else {
        builder = builder.add_system_property("java.awt.headless", "true");
    }

    let config = builder.build()?;
    let vm = VM::new(config).await?;
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match vm.invoke_main(&arg_refs).await {
        Ok(_) | Err(Error::Exit(0)) => Ok(vm),
        Err(err) => Err(err),
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn jpc_boots_freedos_and_launches_shareware_doom() -> ristretto_vm::Result<()> {
        let args = vec!["--headless-test".to_string(), "--doom".to_string()];
        let _vm = start_jpc(None, &args).await?;
        Ok(())
    }
}
