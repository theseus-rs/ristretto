//! Integration tests for the `keytool` CLI binary (`CARGO_BIN_EXE_keytool`) and `OpenJDK` 25
//! differential parity & cross-interoperability checks.

#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning tests"
)]

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const KEYTOOL_BIN: &str = env!("CARGO_BIN_EXE_keytool");

fn local_openjdk_25_keytool() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("keytool")
}

#[test]
fn test_cli_help_version_and_error_exit_codes() -> Result<(), Box<dyn Error>> {
    // -version with -J options and RISTRETTO_LOG enabled
    let version = Command::new(KEYTOOL_BIN)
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
            .any(|line| line.starts_with("keytool ")),
        "unexpected -version output: {version_stdout:?}"
    );

    // -help -> exit 0, usage on stderr
    let help = Command::new(KEYTOOL_BIN).arg("-help").output()?;
    assert_eq!(Some(0), help.status.code());
    let help_stderr = String::from_utf8_lossy(&help.stderr);
    assert!(help_stderr.contains("Key and Certificate Management Tool"));
    assert!(help_stderr.contains("-genkeypair"));

    // -genkeypair --help -> exit 0
    let genkeypair_help = Command::new(KEYTOOL_BIN)
        .args(["-genkeypair", "--help"])
        .output()?;
    assert_eq!(Some(0), genkeypair_help.status.code());
    assert!(String::from_utf8_lossy(&genkeypair_help.stderr).contains("keytool -genkeypair"));

    // No arguments -> exit 0 (keytool prints usage and succeeds)
    let no_args = Command::new(KEYTOOL_BIN).output()?;
    assert_eq!(Some(0), no_args.status.code());

    // Illegal option -> exit 1
    let bad_flag = Command::new(KEYTOOL_BIN)
        .arg("-unknown-keytool-flag")
        .output()?;
    assert_eq!(Some(1), bad_flag.status.code());
    assert!(String::from_utf8_lossy(&bad_flag.stderr).contains("Illegal option"));

    // Missing keystore -> exit 1
    let missing = Command::new(KEYTOOL_BIN)
        .args([
            "-list",
            "-keystore",
            "/nonexistent/missing.p12",
            "-storepass",
            "changeit",
        ])
        .output()?;
    assert_eq!(Some(1), missing.status.code());
    assert!(String::from_utf8_lossy(&missing.stdout).contains("keytool error:"));

    // Bare -J -> exit 1
    let bare_j = Command::new(KEYTOOL_BIN)
        .args(["-J", "-version"])
        .output()?;
    assert_eq!(Some(1), bare_j.status.code());
    let bare_j_stderr = String::from_utf8_lossy(&bare_j.stderr);
    assert!(bare_j_stderr.contains("The -J option should not be followed by a space"));

    // Verify exact exit-code parity against local OpenJDK 25 keytool when installed.
    if let Some(openjdk_keytool) = local_openjdk_25_keytool() {
        let cases: [(&[&str], Option<i32>); 7] = [
            (
                &["-J-Duser.language=en", "-J-Xmx256m", "-version"],
                version.status.code(),
            ),
            (&["-help"], help.status.code()),
            (&["-genkeypair", "--help"], genkeypair_help.status.code()),
            (&[], no_args.status.code()),
            (&["-unknown-keytool-flag"], bad_flag.status.code()),
            (
                &[
                    "-list",
                    "-keystore",
                    "/nonexistent/missing.p12",
                    "-storepass",
                    "changeit",
                ],
                missing.status.code(),
            ),
            (&["-J", "-version"], bare_j.status.code()),
        ];
        for (args, ristretto_code) in cases {
            let jdk_status = Command::new(&openjdk_keytool).args(args).output()?.status;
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
    // JAVA_VERSION + CLASSPATH + invalid -J option exercises env handling, launcher_class_path,
    // and apply_vm_options error.
    let separator = if cfg!(windows) { ";" } else { ":" };
    let bad_vm_opt = Command::new(KEYTOOL_BIN)
        .env("JAVA_VERSION", "25")
        .env("CLASSPATH", format!("a.jar{separator}{separator}b.jar"))
        .args(["-J-Xmxbad", "-version"])
        .output()?;
    assert_eq!(Some(1), bad_vm_opt.status.code());
    assert!(String::from_utf8_lossy(&bad_vm_opt.stderr).contains("Invalid maximum heap size"));

    // -J-Xss1 passes parse_memory_size but fails ConfigurationBuilder::build().
    let bad_stack = Command::new(KEYTOOL_BIN)
        .args(["-J-Xss1", "-version"])
        .output()?;
    assert_eq!(Some(1), bad_stack.status.code());
    assert!(String::from_utf8_lossy(&bad_stack.stderr).contains("Maximum Java stack size"));

    // Invalid RISTRETTO_JDK_HOME fails KeyTool::new cleanly without network I/O.
    let missing_jdk = tempfile::tempdir()?;
    let vm_fail = Command::new(KEYTOOL_BIN)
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
fn test_cli_keystore_operations_and_openjdk_interop() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let ks_path = temp_dir.path().join("cli-test.p12");
    let cert_path = temp_dir.path().join("cli-test.pem");

    // Generate RSA keypair via CLI.
    let genkeypair = Command::new(KEYTOOL_BIN)
        .args([
            "-J-Duser.language=en",
            "-J-Dkeystore.pkcs12.certPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.keyPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.macIterationCount=100",
            "-genkeypair",
            "-alias",
            "web",
            "-keyalg",
            "RSA",
            "-keysize",
            "1024",
            "-dname",
            "CN=cli.example.com, O=Ristretto",
            "-validity",
            "365",
            "-storetype",
            "PKCS12",
            "-storepass",
            "changeit",
            "-keystore",
        ])
        .arg(&ks_path)
        .output()?;
    assert_eq!(
        Some(0),
        genkeypair.status.code(),
        "keytool -genkeypair failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&genkeypair.stdout),
        String::from_utf8_lossy(&genkeypair.stderr)
    );
    assert!(ks_path.is_file());

    // List via CLI.
    let list = Command::new(KEYTOOL_BIN)
        .args(["-J-Duser.language=en", "-list", "-v", "-keystore"])
        .arg(&ks_path)
        .args(["-storepass", "changeit"])
        .output()?;
    assert_eq!(Some(0), list.status.code());
    let list_stdout = String::from_utf8_lossy(&list.stdout);
    assert!(list_stdout.contains("Alias name: web"));
    assert!(list_stdout.contains("CN=cli.example.com, O=Ristretto"));

    // Export PEM cert via CLI.
    let export = Command::new(KEYTOOL_BIN)
        .args([
            "-exportcert",
            "-rfc",
            "-alias",
            "web",
            "-storepass",
            "changeit",
            "-keystore",
        ])
        .arg(&ks_path)
        .arg("-file")
        .arg(&cert_path)
        .output()?;
    assert_eq!(Some(0), export.status.code());
    let pem = fs::read_to_string(&cert_path)?;
    assert!(pem.contains("-----BEGIN CERTIFICATE-----"));

    // Verify with OpenJDK 25 keytool when installed.
    if let Some(openjdk_keytool) = local_openjdk_25_keytool() {
        let jdk_list = Command::new(&openjdk_keytool)
            .args(["-J-Duser.language=en", "-list", "-v", "-keystore"])
            .arg(&ks_path)
            .args(["-storepass", "changeit"])
            .output()?;
        assert_eq!(Some(0), jdk_list.status.code());
        let jdk_stdout = String::from_utf8_lossy(&jdk_list.stdout);
        assert!(jdk_stdout.contains("Alias name: web"));
        assert!(jdk_stdout.contains("CN=cli.example.com, O=Ristretto"));

        let jdk_print = Command::new(&openjdk_keytool)
            .args(["-J-Duser.language=en", "-printcert", "-file"])
            .arg(&cert_path)
            .output()?;
        assert_eq!(Some(0), jdk_print.status.code());
        assert!(
            String::from_utf8_lossy(&jdk_print.stdout)
                .contains("Owner: CN=cli.example.com, O=Ristretto")
        );
    }

    Ok(())
}
