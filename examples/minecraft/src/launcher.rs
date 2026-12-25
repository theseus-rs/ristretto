//! Builds the embedded Ristretto JVM configuration and launches Minecraft Java Edition.

use crate::auth::AuthSession;
use crate::download::PreparedGame;
use crate::manifest::build_game_arguments;
use crate::mappings::MinecraftClientSymbols;
use crate::options::{Options, QuickPlay};
use ristretto_gc::GarbageCollector;
use ristretto_vm::{ClassPath, ConfigurationBuilder, Error, Thread, VM};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// Maps a Mojang `javaVersion.majorVersion` to Ristretto's pinned Corretto LTS version string.
pub(crate) fn corretto_version_for_major(major: u32) -> String {
    match major {
        8 => ristretto_classloader::JAVA_8_VERSION.to_string(),
        11 => ristretto_classloader::JAVA_11_VERSION.to_string(),
        17 => ristretto_classloader::JAVA_17_VERSION.to_string(),
        21 => ristretto_classloader::JAVA_21_VERSION.to_string(),
        25 => ristretto_classloader::JAVA_25_VERSION.to_string(),
        other => other.to_string(),
    }
}

/// Resolves the Amazon Corretto JDK required by `prepared.details` and builds a configured
/// Ristretto [`VM`] plus the expanded Minecraft game arguments.
pub(crate) async fn create_minecraft_vm(
    prepared: &PreparedGame,
    options: &Options,
    session: &AuthSession,
) -> Result<(Arc<VM>, Vec<String>), String> {
    let required_major = prepared
        .details
        .java_version
        .as_ref()
        .map_or(21, |spec| spec.major_version);
    let corretto_version = corretto_version_for_major(required_major);

    println!("[vm] Resolving Java {required_major} runtime ({corretto_version})...");
    let (java_home, _, _) = ristretto_classloader::runtime::version_class_loader(&corretto_version)
        .await
        .map_err(|err| format!("failed to resolve Java {required_major} runtime: {err}"))?;

    let natives_str = prepared.natives_dir.to_string_lossy().into_owned();
    let game_dir_str = prepared.game_dir.to_string_lossy().into_owned();
    let class_path = ClassPath::from(&prepared.classpath_jars);

    let gc_config = ristretto_gc::ConfigurationBuilder::new()
        .max_heap_bytes(options.memory_bytes)
        .build();
    let garbage_collector = GarbageCollector::with_config(gc_config);

    let config = ConfigurationBuilder::new()
        .java_home(java_home)
        .class_path(class_path)
        .main_class(&prepared.details.main_class)
        .max_heap_size(options.memory_bytes)
        .garbage_collector(garbage_collector)
        .allow_native_memory_access(true)
        .interpreted(options.interpreted)
        .check_jni(options.check_jni)
        .add_system_property("java.library.path", &natives_str)
        .add_system_property("jna.tmpdir", &natives_str)
        .add_system_property("org.lwjgl.system.SharedLibraryExtractPath", &natives_str)
        .add_system_property("io.netty.native.workdir", &natives_str)
        .add_system_property("minecraft.launcher.brand", "ristretto")
        .add_system_property("minecraft.launcher.version", env!("CARGO_PKG_VERSION"))
        .add_system_property("user.dir", &game_dir_str)
        .build()
        .map_err(|err| format!("failed to build Ristretto VM configuration: {err}"))?;

    let vm = VM::new(config)
        .await
        .map_err(|err| format!("failed to initialize Ristretto VM: {err}"))?;

    let game_args = build_launch_args(prepared, options, session);
    Ok((vm, game_args))
}

/// Builds the full list of arguments passed to `net.minecraft.client.main.Main.main(String[])`.
pub(crate) fn build_launch_args(
    prepared: &PreparedGame,
    options: &Options,
    session: &AuthSession,
) -> Vec<String> {
    let mut features = HashMap::new();
    features.insert("is_demo_user", session.is_demo);
    features.insert(
        "has_custom_resolution",
        options.width.is_some() || options.height.is_some(),
    );

    let mut vars = HashMap::new();
    vars.insert("auth_player_name", session.username.clone());
    vars.insert("version_name", prepared.details.id.clone());
    vars.insert(
        "game_directory",
        prepared.game_dir.to_string_lossy().into_owned(),
    );
    vars.insert(
        "assets_root",
        prepared.assets_dir.to_string_lossy().into_owned(),
    );
    vars.insert("assets_index_name", prepared.details.assets.clone());
    vars.insert("auth_uuid", session.uuid.clone());
    vars.insert("auth_access_token", session.access_token.clone());
    vars.insert("clientid", session.client_id.clone());
    vars.insert("auth_xuid", session.xuid.clone());
    vars.insert("version_type", prepared.details.version_type.clone());
    vars.insert("user_type", "msa".to_string());
    vars.insert("user_properties", "{}".to_string());

    if options.width.is_some() || options.height.is_some() {
        vars.insert("resolution_width", options.width.unwrap_or(854).to_string());
        vars.insert(
            "resolution_height",
            options.height.unwrap_or(480).to_string(),
        );
    }

    match &options.quick_play {
        Some(QuickPlay::Singleplayer(world)) => {
            features.insert("is_quick_play_singleplayer", true);
            vars.insert("quickPlaySingleplayer", world.clone());
        }
        Some(QuickPlay::Multiplayer(server)) => {
            features.insert("is_quick_play_multiplayer", true);
            vars.insert("quickPlayMultiplayer", server.clone());
        }
        None => {}
    }

    let mut args = build_game_arguments(&prepared.details, &prepared.platform, &features, &vars);
    // In unauthenticated `--demo` or `--offline` launches, enable Minecraft's built-in offline
    // services mode so authlib and Realms skip online profile/key/JWT requests with dummy demo
    // credentials (which otherwise fail with HTTP 401, SignedJWT, or TLS handshake errors).
    if (session.is_demo || options.offline)
        && !args.iter().any(|arg| arg == "--offlineDeveloperMode")
    {
        args.push("--offlineDeveloperMode".to_string());
    }
    args
}

/// Invokes `Main.main` and waits for all non-daemon threads until Minecraft exits cleanly.
pub(crate) async fn run_minecraft(vm: &Arc<VM>, game_args: &[String]) -> Result<(), String> {
    let arg_refs: Vec<&str> = game_args.iter().map(String::as_str).collect();
    println!(
        "[vm] Launching Minecraft (main: {}, {} classpath JARs)...",
        vm.configuration()
            .main_class()
            .map_or("unknown", String::as_str),
        count_classpath_entries(vm),
    );
    let invoke_result = vm.invoke_main(&arg_refs).await;
    match invoke_result {
        Ok(_) | Err(Error::Exit(0)) => {}
        Err(Error::Exit(code)) => {
            return Err(format!("Minecraft exited with status code {code}"));
        }
        Err(err) => return Err(format!("Minecraft threw an error: {err}")),
    }
    vm.wait_for_non_daemon_threads()
        .await
        .map_err(|err| format!("error waiting for Minecraft threads: {err}"))?;
    Ok(())
}

/// Pre-seeds `onboardAccessibility:false` in `<game_dir>/options.txt` so automated title-screen
/// launches proceed straight to `TitleScreen` without invoking `AccessibilityOnboardingScreen`
/// UI callbacks from off the render thread.
pub(crate) fn ensure_onboarding_disabled(game_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(game_dir)
        .map_err(|err| format!("failed to create {}: {err}", game_dir.display()))?;
    let options_path = game_dir.join("options.txt");
    let mut updated = Vec::new();
    let mut found = false;
    if options_path.exists() {
        let existing = fs::read_to_string(&options_path)
            .map_err(|err| format!("failed to read {}: {err}", options_path.display()))?;
        for line in existing.lines() {
            if line.starts_with("onboardAccessibility:") {
                updated.push("onboardAccessibility:false".to_string());
                found = true;
            } else {
                updated.push(line.to_string());
            }
        }
    }
    if !found {
        updated.push("onboardAccessibility:false".to_string());
    }
    let mut contents = updated.join("\n");
    contents.push('\n');
    fs::write(&options_path, contents)
        .map_err(|err| format!("failed to write {}: {err}", options_path.display()))
}

/// Runs Minecraft while watching `Minecraft.instance.screen` (using `symbols` resolved from
/// Mojang's `client_mappings`), invoking `Minecraft.stop()` once `TitleScreen` is active.
pub(crate) async fn run_minecraft_until_title_screen(
    vm: &Arc<VM>,
    game_dir: &Path,
    game_args: &[String],
    symbols: MinecraftClientSymbols,
    timeout: Duration,
) -> Result<(), String> {
    ensure_onboarding_disabled(game_dir)?;

    let reached = Arc::new(AtomicBool::new(false));
    let stop_watcher = Arc::new(Notify::new());
    let timeout_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let watcher_vm = Arc::clone(vm);
    let watcher_reached = Arc::clone(&reached);
    let watcher_stop = Arc::clone(&stop_watcher);
    let watcher_timeout_error = Arc::clone(&timeout_error);
    let watcher = tokio::spawn(async move {
        watch_for_title_screen_and_stop(
            watcher_vm,
            symbols,
            watcher_reached,
            watcher_stop,
            watcher_timeout_error,
            timeout,
        )
        .await
    });

    let run_result = run_minecraft(vm, game_args).await;
    stop_watcher.notify_one();
    let watcher_result = match watcher.await {
        Ok(res) => res,
        Err(join_err) => Err(format!("TitleScreen watcher task panicked: {join_err}")),
    };

    if let Ok(guard) = timeout_error.lock()
        && let Some(msg) = guard.as_ref()
    {
        return Err(msg.clone());
    }
    watcher_result?;
    run_result?;
    if !reached.load(Ordering::Acquire) {
        return Err("Minecraft exited before TitleScreen became active".to_string());
    }
    Ok(())
}

async fn watch_for_title_screen_and_stop(
    vm: Arc<VM>,
    symbols: MinecraftClientSymbols,
    reached_title_screen: Arc<AtomicBool>,
    stop_watcher: Arc<Notify>,
    timeout_error: Arc<Mutex<Option<String>>>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mc_class_java = ristretto_classloader::JavaStr::cow_from_str(&symbols.minecraft_class);
    let mut last_screen = String::new();

    while Instant::now() < deadline {
        tokio::select! {
            () = stop_watcher.notified() => return Ok(()),
            () = tokio::time::sleep(Duration::from_millis(500)) => {}
        }
        let loader = vm.class_loader().read().await.clone();
        let Some(mc_class) = loader.find_loaded(&mc_class_java).await else {
            continue;
        };
        if !mc_class.is_initialized().unwrap_or(false) {
            continue;
        }
        let Ok(instance) = mc_class.static_value(&symbols.instance_field) else {
            continue;
        };
        if instance.is_null() {
            continue;
        }

        let active_screen = instance
            .as_object_ref()
            .ok()
            .and_then(|obj| obj.value(&symbols.screen_field).ok())
            .filter(|val| !val.is_null())
            .and_then(|val| Some(val.as_object_ref().ok()?.class().name().to_string()));

        if let Some(screen_name) = active_screen {
            if screen_name != last_screen {
                println!(
                    "[test] active Minecraft screen: {screen_name} (target TitleScreen: {})",
                    symbols.title_screen_class
                );
                if symbols.onboarding_screen_class.as_deref() == Some(screen_name.as_str()) {
                    println!(
                        "[test] AccessibilityOnboardingScreen active; waiting for TitleScreen..."
                    );
                }
                last_screen = screen_name.clone();
            }
            if screen_name == symbols.title_screen_class {
                // Let TitleScreen render briefly before requesting a clean in-game stop.
                tokio::time::sleep(Duration::from_secs(1)).await;
                reached_title_screen.store(true, Ordering::Release);
                let observer = Thread::new(&Arc::downgrade(&vm), 9_000_000);
                observer
                    .invoke(
                        &symbols.minecraft_class,
                        &symbols.stop_method,
                        std::slice::from_ref(&instance),
                    )
                    .await
                    .map_err(|err| format!("failed to invoke Minecraft.stop(): {err}"))?;
                println!("[test] invoked Minecraft.stop() after reaching TitleScreen");
                return Ok(());
            }
        }
    }

    let diagnostic = format!(
        "timed out after {}s waiting for TitleScreen ({}); last screen: '{last_screen}'",
        timeout.as_secs(),
        symbols.title_screen_class
    );
    // Record the timeout diagnostic BEFORE signaling VM shutdown so the launcher surfaces the
    // timeout message even if shutdown causes `run_minecraft` to return immediately.
    if let Ok(mut guard) = timeout_error.lock() {
        *guard = Some(diagnostic.clone());
    }
    let _ = vm.shutdown(0).await;
    Err(diagnostic)
}

fn count_classpath_entries(vm: &VM) -> usize {
    vm.configuration().class_path().iter().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_major_versions_to_pinned_corretto_constants() {
        assert_eq!(
            corretto_version_for_major(8),
            ristretto_classloader::JAVA_8_VERSION
        );
        assert_eq!(
            corretto_version_for_major(11),
            ristretto_classloader::JAVA_11_VERSION
        );
        assert_eq!(
            corretto_version_for_major(17),
            ristretto_classloader::JAVA_17_VERSION
        );
        assert_eq!(
            corretto_version_for_major(21),
            ristretto_classloader::JAVA_21_VERSION
        );
        assert_eq!(
            corretto_version_for_major(25),
            ristretto_classloader::JAVA_25_VERSION
        );
        assert_eq!(corretto_version_for_major(26), "26");
    }

    #[test]
    fn launch_args_enable_offline_developer_mode_only_for_demo_or_offline() -> Result<(), String> {
        use crate::manifest::{Platform, VersionDetails};
        use std::path::PathBuf;

        let details: VersionDetails = serde_json::from_str(
            r#"{
                "id": "1.21.11",
                "type": "release",
                "mainClass": "net.minecraft.client.main.Main",
                "assets": "29",
                "assetIndex": { "id": "29", "sha1": "0", "size": 1, "totalSize": 1, "url": "https://example.invalid/i.json" },
                "downloads": {
                    "client": { "sha1": "0", "size": 1, "url": "https://example.invalid/c.jar" }
                },
                "libraries": [],
                "arguments": {
                    "game": [
                        "--username", "${auth_player_name}",
                        "--version", "${version_name}",
                        { "rules": [{ "action": "allow", "features": { "is_demo_user": true } }], "value": "--demo" }
                    ]
                }
            }"#,
        )
        .map_err(|err| err.to_string())?;

        let prepared = PreparedGame {
            details,
            platform: Platform {
                os_name: "osx",
                arch: "arm64",
            },
            game_dir: PathBuf::from("/tmp/mc"),
            assets_dir: PathBuf::from("/tmp/mc/assets"),
            natives_dir: PathBuf::from("/tmp/mc/natives"),
            client_jar: PathBuf::from("/tmp/mc/client.jar"),
            classpath_jars: Vec::new(),
        };

        let mut options = Options {
            version: "1.21.11".to_string(),
            game_dir: PathBuf::from("/tmp/mc"),
            memory_bytes: 2 * 1024 * 1024 * 1024,
            width: None,
            height: None,
            demo: false,
            login: false,
            msa_client_id: None,
            quick_play: None,
            download_only: false,
            offline: false,
            interpreted: false,
            check_jni: false,
        };

        let demo_args = build_launch_args(&prepared, &options, &AuthSession::demo());
        assert!(demo_args.iter().any(|a| a == "--demo"));
        assert!(demo_args.iter().any(|a| a == "--offlineDeveloperMode"));

        let signed_in = AuthSession {
            username: "Steve".to_string(),
            uuid: "1234567890abcdef1234567890abcdef".to_string(),
            access_token: "tok".to_string(),
            client_id: "cid".to_string(),
            xuid: "123".to_string(),
            is_demo: false,
        };
        let online_args = build_launch_args(&prepared, &options, &signed_in);
        assert!(!online_args.iter().any(|a| a == "--demo"));
        assert!(!online_args.iter().any(|a| a == "--offlineDeveloperMode"));

        options.offline = true;
        let offline_args = build_launch_args(&prepared, &options, &signed_in);
        assert!(offline_args.iter().any(|a| a == "--offlineDeveloperMode"));
        Ok(())
    }

    #[test]
    fn ensure_onboarding_disabled_creates_and_updates_options_txt() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let options_path = dir.path().join("options.txt");

        ensure_onboarding_disabled(dir.path())?;
        let initial = fs::read_to_string(&options_path).map_err(|err| err.to_string())?;
        assert_eq!(initial, "onboardAccessibility:false\n");

        fs::write(
            &options_path,
            "fov:70\nonboardAccessibility:true\nlang:en_us\n",
        )
        .map_err(|err| err.to_string())?;
        ensure_onboarding_disabled(dir.path())?;
        let updated = fs::read_to_string(&options_path).map_err(|err| err.to_string())?;
        assert_eq!(updated, "fov:70\nonboardAccessibility:false\nlang:en_us\n");
        Ok(())
    }
}
