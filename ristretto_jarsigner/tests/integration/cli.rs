//! Integration tests for the `jarsigner` CLI binary (`CARGO_BIN_EXE_jarsigner`) and `OpenJDK` 25
//! differential parity checks.

#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning tests"
)]

use ristretto_jar::{JarBuilder, UpdateOptions, list_jar, update_jar};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const JARSIGNER_BIN: &str = env!("CARGO_BIN_EXE_jarsigner");

fn local_openjdk_25_jarsigner() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("jarsigner")
}

fn local_openjdk_25_keytool() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("keytool")
}

fn create_sample_jar(path: &Path) -> Result<(), Box<dyn Error>> {
    let bytes = JarBuilder::new()
        .main_class("demo.Main")
        .add_bytes("greeting.txt", b"Hello from jarsigner CLI test!\n")
        .add_bytes("demo/payload.dat", b"0123456789abcdef")
        .finish_bytes()?;
    fs::write(path, bytes)?;
    Ok(())
}

fn generate_cli_keystore(keytool: &Path, keystore: &Path) -> Result<(), Box<dyn Error>> {
    let keytool_out = Command::new(keytool)
        .args([
            "-J-Dkeystore.pkcs12.certPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.keyPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.macIterationCount=100",
            "-genkeypair",
            "-alias",
            "clikey",
            "-keyalg",
            "EC",
            "-keysize",
            "256",
            "-validity",
            "365",
            "-dname",
            "CN=CLI Signer, O=Ristretto, C=US",
            "-storetype",
            "PKCS12",
            "-storepass",
            "changeit",
            "-keypass",
            "changeit",
            "-keystore",
        ])
        .arg(keystore)
        .output()?;
    assert!(
        keytool_out.status.success(),
        "keytool failed: {}",
        String::from_utf8_lossy(&keytool_out.stderr)
    );
    Ok(())
}

fn assert_openjdk_25_cli_parity(
    openjdk_jarsigner: &Path,
    keystore: &Path,
    signed_jar: &Path,
    tampered_jar: &Path,
    strict_no_ks_code: Option<i32>,
    tampered_code: Option<i32>,
) -> Result<(), Box<dyn Error>> {
    let jdk_verify = Command::new(openjdk_jarsigner)
        .args(["-verify", "-strict", "-storepass", "changeit", "-keystore"])
        .arg(keystore)
        .arg(signed_jar)
        .arg("clikey")
        .output()?;
    assert_eq!(Some(0), jdk_verify.status.code());

    let jdk_strict_no_ks = Command::new(openjdk_jarsigner)
        .args(["-verify", "-strict"])
        .arg(signed_jar)
        .output()?;
    assert_eq!(jdk_strict_no_ks.status.code(), strict_no_ks_code);

    let jdk_tampered = Command::new(openjdk_jarsigner)
        .arg("-verify")
        .arg(tampered_jar)
        .output()?;
    assert_eq!(jdk_tampered.status.code(), tampered_code);
    Ok(())
}

#[test]
fn test_cli_help_version_and_error_exit_codes() -> Result<(), Box<dyn Error>> {
    // -version with -J options and RISTRETTO_LOG.
    let version = Command::new(JARSIGNER_BIN)
        .env("RISTRETTO_LOG", "ristretto_vm::vm::bootstrap=debug")
        .args(["-J-Duser.language=en", "-J-Xmx256m", "-version"])
        .output()?;
    assert_eq!(Some(0), version.status.code());
    let version_stdout = String::from_utf8_lossy(&version.stdout);
    assert!(
        version_stdout.contains("Class file version Java "),
        "{version_stdout}"
    );
    assert!(!version_stdout.contains('\x1b'));
    assert!(
        version_stdout
            .lines()
            .any(|line| line.starts_with("jarsigner ")),
        "unexpected -version output: {version_stdout:?}"
    );

    // -help / --help / -h / -?
    let help = Command::new(JARSIGNER_BIN).arg("-help").output()?;
    assert_eq!(Some(0), help.status.code());
    let help_stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help_stdout.contains("Usage: jarsigner"));
    assert!(help_stdout.contains("-verify"));
    assert!(help_stdout.contains("-signedjar"));

    // No arguments -> exit code 0 (prints full usage).
    let no_args = Command::new(JARSIGNER_BIN).output()?;
    assert_eq!(Some(0), no_args.status.code());

    // Invalid flag -> exit code 1.
    let bad_flag = Command::new(JARSIGNER_BIN)
        .arg("-unknown-jarsigner-flag")
        .output()?;
    assert_eq!(Some(1), bad_flag.status.code());

    // Missing JAR -> exit code 1.
    let missing = Command::new(JARSIGNER_BIN)
        .args(["-verify", "/nonexistent/MissingArchive.jar"])
        .output()?;
    assert_eq!(Some(1), missing.status.code());

    // Bare -J -> exit code 1.
    let bare_j = Command::new(JARSIGNER_BIN)
        .args(["-J", "-version"])
        .output()?;
    assert_eq!(Some(1), bare_j.status.code());
    let bare_j_stderr = String::from_utf8_lossy(&bare_j.stderr);
    assert!(bare_j_stderr.contains("The -J option should not be followed by a space"));

    // Verify exact exit-code parity against local OpenJDK 25 jarsigner when installed.
    if let Some(openjdk_jarsigner) = local_openjdk_25_jarsigner() {
        let cases: [(&[&str], Option<i32>); 6] = [
            (
                &["-J-Duser.language=en", "-J-Xmx256m", "-version"],
                version.status.code(),
            ),
            (&["-help"], help.status.code()),
            (&[], no_args.status.code()),
            (&["-unknown-jarsigner-flag"], bad_flag.status.code()),
            (
                &["-verify", "/nonexistent/MissingArchive.jar"],
                missing.status.code(),
            ),
            (&["-J", "-version"], bare_j.status.code()),
        ];
        for (args, ristretto_code) in cases {
            let jdk_status = Command::new(&openjdk_jarsigner).args(args).output()?.status;
            assert_eq!(
                jdk_status.code(),
                ristretto_code,
                "exit code mismatch for args {args:?}"
            );
        }
    }

    Ok(())
}

#[test]
fn test_cli_launcher_error_paths_and_env_vars() -> Result<(), Box<dyn Error>> {
    // JAVA_VERSION + CLASSPATH + invalid -J option exercises env handling and apply_vm_options error.
    let bad_vm_opt = Command::new(JARSIGNER_BIN)
        .env("JAVA_VERSION", "25")
        .env("CLASSPATH", "/tmp/test.jar")
        .args(["-J-Xmxbad", "-version"])
        .output()?;
    assert_eq!(Some(1), bad_vm_opt.status.code());
    assert!(String::from_utf8_lossy(&bad_vm_opt.stderr).contains("Invalid maximum heap size"));

    // -J-Xss1 passes parse_memory_size but fails ConfigurationBuilder::build().
    let bad_stack = Command::new(JARSIGNER_BIN)
        .args(["-J-Xss1", "-version"])
        .output()?;
    assert_eq!(Some(1), bad_stack.status.code());
    assert!(String::from_utf8_lossy(&bad_stack.stderr).contains("Maximum Java stack size"));

    // Invalid RISTRETTO_JDK_HOME fails JarSigner::new cleanly without network I/O.
    let missing_jdk = tempfile::tempdir()?;
    let vm_fail = Command::new(JARSIGNER_BIN)
        .env_remove("RISTRETTO_JDK_25_HOME")
        .env_remove("RISTRETTO_JDKS_DIR")
        .env("RISTRETTO_JDK_HOME", missing_jdk.path())
        .arg("-version")
        .output()?;
    assert_eq!(Some(1), vm_fail.status.code());
    assert_ne!(String::from_utf8_lossy(&vm_fail.stderr).trim(), "");
    Ok(())
}

#[test]
fn test_cli_sign_verify_tamper_and_openjdk_parity() -> Result<(), Box<dyn Error>> {
    let Some(keytool) = local_openjdk_25_keytool() else {
        return Ok(());
    };

    let temp_dir = tempfile::tempdir()?;
    let keystore = temp_dir.path().join("cli.p12");
    generate_cli_keystore(&keytool, &keystore)?;

    let unsigned_jar = temp_dir.path().join("unsigned.jar");
    create_sample_jar(&unsigned_jar)?;
    let signed_jar = temp_dir.path().join("signed.jar");

    let sign = Command::new(JARSIGNER_BIN)
        .arg("-J-Duser.language=en")
        .arg("-keystore")
        .arg(&keystore)
        .args([
            "-storepass",
            "changeit",
            "-sigfile",
            "CLISIG",
            "-digestalg",
            "SHA-256",
            "-sigalg",
            "SHA256withECDSA",
            "-verbose",
            "-signedjar",
        ])
        .arg(&signed_jar)
        .arg(&unsigned_jar)
        .arg("clikey")
        .output()?;
    assert_eq!(
        Some(0),
        sign.status.code(),
        "jarsigner CLI sign failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&sign.stdout),
        String::from_utf8_lossy(&sign.stderr)
    );
    assert!(String::from_utf8_lossy(&sign.stdout).contains("jar signed."));

    let entries: Vec<String> = list_jar(&signed_jar)?
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(entries.contains(&"META-INF/CLISIG.SF".to_string()));
    assert!(entries.contains(&"META-INF/CLISIG.EC".to_string()));

    let verify = Command::new(JARSIGNER_BIN)
        .args([
            "-verify",
            "-verbose",
            "-certs",
            "-strict",
            "-storepass",
            "changeit",
            "-keystore",
        ])
        .arg(&keystore)
        .arg(&signed_jar)
        .arg("clikey")
        .output()?;
    assert_eq!(
        Some(0),
        verify.status.code(),
        "jarsigner CLI verify failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&verify.stdout),
        String::from_utf8_lossy(&verify.stderr)
    );
    let verify_stdout = String::from_utf8_lossy(&verify.stdout);
    assert!(verify_stdout.contains("jar verified."), "{verify_stdout}");
    assert!(verify_stdout.contains("CLI Signer"), "{verify_stdout}");

    let verify_strict_no_ks = Command::new(JARSIGNER_BIN)
        .args(["-verify", "-strict"])
        .arg(&signed_jar)
        .output()?;
    assert_eq!(Some(4), verify_strict_no_ks.status.code());

    let tampered_jar = temp_dir.path().join("tampered.jar");
    fs::copy(&signed_jar, &tampered_jar)?;
    let mut tamper_opts = UpdateOptions::new();
    tamper_opts.add_bytes("greeting.txt", b"corrupted\n", None)?;
    update_jar(&tampered_jar, tamper_opts)?;

    let verify_tampered = Command::new(JARSIGNER_BIN)
        .arg("-verify")
        .arg(&tampered_jar)
        .output()?;
    assert_eq!(Some(1), verify_tampered.status.code());

    if let Some(openjdk_jarsigner) = local_openjdk_25_jarsigner() {
        assert_openjdk_25_cli_parity(
            &openjdk_jarsigner,
            &keystore,
            &signed_jar,
            &tampered_jar,
            verify_strict_no_ks.status.code(),
            verify_tampered.status.code(),
        )?;
    }

    Ok(())
}
