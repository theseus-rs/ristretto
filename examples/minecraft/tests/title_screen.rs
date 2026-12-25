//! End-to-end integration test verifying that Minecraft `1.21.11` downloads, boots on Ristretto,
//! reaches `TitleScreen`, and exits cleanly via `Minecraft.stop()`.

#![forbid(unsafe_code)]
#![cfg(not(target_family = "wasm"))]

use std::process::Command;

#[test]
#[ignore = "requires network access"]
fn minecraft_1_21_11_reaches_title_screen_and_stops_cleanly() {
    let bin = env!("CARGO_BIN_EXE_minecraft");
    let output = Command::new(bin)
        .env("RISTRETTO_MC_STOP_ON_TITLE_SCREEN_SECS", "600")
        .args(["--demo", "--width", "854", "--height", "480"])
        .output()
        .expect("failed to launch minecraft example binary");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("{stdout}");
    if !stderr.is_empty() {
        eprintln!("{stderr}");
    }

    assert!(
        output.status.success(),
        "minecraft binary failed with status {}",
        output.status
    );
    assert!(
        stdout.contains("invoked Minecraft.stop() after reaching TitleScreen"),
        "expected Minecraft to reach TitleScreen and invoke Minecraft.stop()"
    );
    for forbidden in [
        "Failed to fetch user properties",
        "Couldn't look up profile properties",
        "Failed to request yggdrasil public key",
        "Failed to fetch Realms feature flags",
        "Couldn't connect to realms",
    ] {
        assert!(
            !stdout.contains(forbidden) && !stderr.contains(forbidden),
            "unexpected Mojang/Realms online auth error in --demo mode: {forbidden}"
        );
    }
}
