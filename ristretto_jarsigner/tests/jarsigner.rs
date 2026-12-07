//! Integration tests for the `ristretto_jarsigner` Rust library API, multi-JDK support, and
//! `OpenJDK` 25 cross-interoperability.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning async tests"
)]

use ristretto_classfile::JAVA_25;
use ristretto_classloader::{
    DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION,
    runtime,
};
use ristretto_jar::{ExtractOptions, JarBuilder, UpdateOptions, extract_jar, list_jar, update_jar};
use ristretto_jarsigner::{
    ConfigurationBuilder, JarSigner, JarSignerError, STRICT_ALIAS_ERROR, STRICT_CERT_CHAIN_ERROR,
    STRICT_UNSIGNED_ENTRY, SignOptions, VerboseMode, VerifyOptions, apply_vm_options,
    split_vm_options,
};
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Clone, Debug, Default)]
struct SharedBuffer {
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl SharedBuffer {
    fn new() -> Self {
        Self::default()
    }

    async fn take_string(&self) -> String {
        let mut guard = self.bytes.lock().await;
        let text = String::from_utf8_lossy(&guard).into_owned();
        guard.clear();
        text
    }
}

impl Write for SharedBuffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.bytes.try_lock() {
            guard.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct KeystoreSpec<'a> {
    path: &'a Path,
    store_type: &'a str,
    alias: &'a str,
    key_alg: &'a str,
    key_size: &'a str,
    dname: &'a str,
    store_pass: &'a str,
    key_pass: &'a str,
}

fn local_openjdk_25_jarsigner() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("jarsigner")
}

async fn resolve_keytool(java_version: &str) -> Result<PathBuf, Box<dyn Error>> {
    if java_version == DEFAULT_JAVA_VERSION
        && let Some(keytool) = ristretto_test_util::jdk::find_openjdk_25_tool("keytool")
    {
        return Ok(keytool);
    }
    let (jdk_home, _, _) = runtime::version_class_loader(java_version).await?;
    Ok(ristretto_test_util::jdk::tool_path(&jdk_home, "keytool"))
}

fn generate_keystore(keytool: &Path, spec: &KeystoreSpec<'_>) -> Result<(), Box<dyn Error>> {
    let mut command = Command::new(keytool);
    if spec.store_type.eq_ignore_ascii_case("PKCS12") {
        // Keep PKCS12 PBKDF2 iteration counts fast for test keystores (still standard RFC 7292
        // PKCS12 fully interoperable with OpenJDK 25 jarsigner).
        command.args([
            "-J-Dkeystore.pkcs12.certPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.keyPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.macIterationCount=100",
        ]);
    }
    let output = command
        .args([
            "-genkeypair",
            "-alias",
            spec.alias,
            "-keyalg",
            spec.key_alg,
            "-keysize",
            spec.key_size,
            "-validity",
            "365",
            "-dname",
            spec.dname,
            "-storetype",
            spec.store_type,
            "-storepass",
            spec.store_pass,
            "-keypass",
            spec.key_pass,
            "-keystore",
        ])
        .arg(spec.path)
        .output()?;
    assert!(
        output.status.success(),
        "keytool failed for {}/{}:\nstdout:\n{}\nstderr:\n{}",
        spec.store_type,
        spec.key_alg,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn create_sample_jar(path: &Path) -> Result<(), Box<dyn Error>> {
    let bytes = JarBuilder::new()
        .main_class("com.example.App")
        .add_bytes("hello.txt", b"Hello from ristretto_jarsigner!\n")
        .add_bytes("com/example/data.bin", b"\xCA\xFE\xBA\xBE\x00\x00\x00\x45")
        .finish_bytes()?;
    fs::write(path, bytes)?;
    Ok(())
}

fn expect_jarsigner_err<T>(
    result: Result<T, JarSignerError>,
    message: &str,
) -> Result<JarSignerError, Box<dyn Error>> {
    match result {
        Ok(_) => Err(message.into()),
        Err(error) => Ok(error),
    }
}

async fn verify_rsa_signing_and_strict_checks(
    jarsigner: &JarSigner,
    stdout_buffer: &SharedBuffer,
    stderr_buffer: &SharedBuffer,
    unsigned_jar: &Path,
    rsa_p12: &Path,
    rsa_signed_jar: &Path,
) -> Result<(), Box<dyn Error>> {
    let unsigned_strict_err = expect_jarsigner_err(
        jarsigner
            .verify(&VerifyOptions::new(unsigned_jar).strict(true))
            .await,
        "unsigned JAR must fail under -strict",
    )?;
    assert_eq!(STRICT_UNSIGNED_ENTRY, unsigned_strict_err.exit_code());
    assert!(unsigned_strict_err.has_strict_warning(STRICT_UNSIGNED_ENTRY));
    let _ = stdout_buffer.take_string().await;
    let _ = stderr_buffer.take_string().await;

    let rsa_sign_options = SignOptions::new(unsigned_jar, "rsakey")
        .keystore(rsa_p12)
        .store_pass("changeit")
        .store_type("PKCS12")
        .key_pass("changeit")
        .sig_file("MYRSA")
        .signed_jar(rsa_signed_jar)
        .digest_alg("SHA-256")
        .sig_alg("SHA256withRSA")
        .verbose(true)
        .internal_sf(true)
        .sections_only(true);
    jarsigner.sign(&rsa_sign_options).await?;
    let sign_out = stdout_buffer.take_string().await;
    assert!(
        sign_out.contains("jar signed."),
        "expected 'jar signed.' in stdout, got: {sign_out:?}"
    );
    let _ = stderr_buffer.take_string().await;

    let signed_entries: Vec<String> = list_jar(rsa_signed_jar)?
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(signed_entries.contains(&"META-INF/MANIFEST.MF".to_string()));
    assert!(signed_entries.contains(&"META-INF/MYRSA.SF".to_string()));
    assert!(signed_entries.contains(&"META-INF/MYRSA.RSA".to_string()));

    let rsa_verify_options = VerifyOptions::new(rsa_signed_jar)
        .keystore(rsa_p12)
        .store_pass("changeit")
        .store_type("PKCS12")
        .verbose_mode(VerboseMode::All)
        .certs(true)
        .strict(true)
        .alias("rsakey");
    jarsigner.verify(&rsa_verify_options).await?;
    let verify_out = stdout_buffer.take_string().await;
    assert!(verify_out.contains("jar verified."), "{verify_out:?}");
    assert!(verify_out.contains("Ristretto RSA Test"), "{verify_out:?}");
    let _ = stderr_buffer.take_string().await;

    let no_ks_err = expect_jarsigner_err(
        jarsigner
            .verify(&VerifyOptions::new(rsa_signed_jar).strict(true))
            .await,
        "self-signed JAR without keystore must fail under -strict",
    )?;
    assert_eq!(STRICT_CERT_CHAIN_ERROR, no_ks_err.exit_code());
    assert!(no_ks_err.has_strict_warning(STRICT_CERT_CHAIN_ERROR));
    let _ = stdout_buffer.take_string().await;

    let wrong_alias_err = expect_jarsigner_err(
        jarsigner
            .verify(
                &VerifyOptions::new(rsa_signed_jar)
                    .keystore(rsa_p12)
                    .store_pass("changeit")
                    .strict(true)
                    .alias("otheralias"),
            )
            .await,
        "wrong alias must fail under -strict",
    )?;
    assert_eq!(STRICT_ALIAS_ERROR, wrong_alias_err.exit_code());
    assert!(wrong_alias_err.has_strict_warning(STRICT_ALIAS_ERROR));
    let _ = stdout_buffer.take_string().await;
    Ok(())
}

async fn verify_tamper_detection(
    jarsigner: &JarSigner,
    stdout_buffer: &SharedBuffer,
    stderr_buffer: &SharedBuffer,
    temp_dir: &Path,
    rsa_signed_jar: &Path,
) -> Result<(), Box<dyn Error>> {
    // Modified signed entry -> JarSignerError::Failed (exit code 1).
    let tampered_jar = temp_dir.join("tampered.jar");
    fs::copy(rsa_signed_jar, &tampered_jar)?;
    let mut tamper_opts = UpdateOptions::new();
    tamper_opts.add_bytes("hello.txt", b"TAMPERED PAYLOAD!\n", None)?;
    update_jar(&tampered_jar, tamper_opts)?;

    let tamper_err = expect_jarsigner_err(
        jarsigner.verify(&VerifyOptions::new(&tampered_jar)).await,
        "tampered JAR must fail verification",
    )?;
    assert!(matches!(tamper_err, JarSignerError::Failed));
    assert_eq!(1, tamper_err.exit_code());
    let tamper_out = format!(
        "{}{}",
        stdout_buffer.take_string().await,
        stderr_buffer.take_string().await
    );
    assert!(
        tamper_out.contains("SecurityException"),
        "expected SecurityException in tamper output, got: {tamper_out:?}"
    );

    // Bit-flipped PKCS#7 signature block -> JarSignerError::Failed (exit code 1).
    let extracted_sig_dir = temp_dir.join("extracted-sig");
    extract_jar(
        rsa_signed_jar,
        &ExtractOptions {
            target_dir: extracted_sig_dir.clone(),
            keep_old_files: false,
            files: vec!["META-INF/MYRSA.RSA".to_string()],
        },
    )?;
    let mut flipped_sig_bytes = fs::read(extracted_sig_dir.join("META-INF/MYRSA.RSA"))?;
    let Some(last_byte) = flipped_sig_bytes.last_mut() else {
        return Err("signature block must be non-empty".into());
    };
    *last_byte ^= 0xFF;

    let flipped_sig_jar = temp_dir.join("flipped-sig.jar");
    fs::copy(rsa_signed_jar, &flipped_sig_jar)?;
    let mut flipped_sig_opts = UpdateOptions::new();
    flipped_sig_opts.add_bytes("META-INF/MYRSA.RSA", flipped_sig_bytes, None)?;
    update_jar(&flipped_sig_jar, flipped_sig_opts)?;

    let flipped_sig_err = expect_jarsigner_err(
        jarsigner
            .verify(&VerifyOptions::new(&flipped_sig_jar))
            .await,
        "bit-flipped signature block must fail verification",
    )?;
    assert!(matches!(flipped_sig_err, JarSignerError::Failed));
    assert_eq!(1, flipped_sig_err.exit_code());
    let flipped_out = format!(
        "{}{}",
        stdout_buffer.take_string().await,
        stderr_buffer.take_string().await
    );
    assert!(
        flipped_out.contains("SecurityException"),
        "expected SecurityException for bit-flipped signature, got: {flipped_out:?}"
    );
    Ok(())
}

async fn verify_unsigned_entry_detection(
    jarsigner: &JarSigner,
    stdout_buffer: &SharedBuffer,
    stderr_buffer: &SharedBuffer,
    temp_dir: &Path,
    rsa_p12: &Path,
    rsa_signed_jar: &Path,
) -> Result<(), Box<dyn Error>> {
    // Unparsable signature block -> OpenJDK treats archive as unsigned; under -strict exits 16.
    let unparsable_sig_jar = temp_dir.join("unparsable-sig.jar");
    fs::copy(rsa_signed_jar, &unparsable_sig_jar)?;
    let mut unparsable_sig_opts = UpdateOptions::new();
    unparsable_sig_opts.add_bytes("META-INF/MYRSA.RSA", b"not-a-valid-pkcs7-block", None)?;
    update_jar(&unparsable_sig_jar, unparsable_sig_opts)?;

    let unparsable_sig_err = expect_jarsigner_err(
        jarsigner
            .verify(&VerifyOptions::new(&unparsable_sig_jar).strict(true))
            .await,
        "unparsable signature block must fail under -strict",
    )?;
    assert_eq!(STRICT_UNSIGNED_ENTRY, unparsable_sig_err.exit_code());
    assert!(unparsable_sig_err.has_strict_warning(STRICT_UNSIGNED_ENTRY));
    let _ = stdout_buffer.take_string().await;
    let _ = stderr_buffer.take_string().await;

    // Extra unsigned entry -> 16 with keystore, 20 (4 | 16) without keystore.
    let extra_entry_jar = temp_dir.join("extra-unsigned.jar");
    fs::copy(rsa_signed_jar, &extra_entry_jar)?;
    let mut extra_opts = UpdateOptions::new();
    extra_opts.add_bytes("unsigned.txt", b"added after signing\n", None)?;
    update_jar(&extra_entry_jar, extra_opts)?;

    let extra_strict_ks_err = expect_jarsigner_err(
        jarsigner
            .verify(
                &VerifyOptions::new(&extra_entry_jar)
                    .keystore(rsa_p12)
                    .store_pass("changeit")
                    .strict(true),
            )
            .await,
        "extra unsigned entry must fail under -strict",
    )?;
    assert_eq!(STRICT_UNSIGNED_ENTRY, extra_strict_ks_err.exit_code());
    assert!(extra_strict_ks_err.has_strict_warning(STRICT_UNSIGNED_ENTRY));
    let _ = stdout_buffer.take_string().await;

    let extra_strict_no_ks_err = expect_jarsigner_err(
        jarsigner
            .verify(&VerifyOptions::new(&extra_entry_jar).strict(true))
            .await,
        "extra unsigned entry without keystore must return combined bitmask",
    )?;
    assert_eq!(
        STRICT_CERT_CHAIN_ERROR | STRICT_UNSIGNED_ENTRY,
        extra_strict_no_ks_err.exit_code()
    );
    assert!(extra_strict_no_ks_err.has_strict_warning(STRICT_CERT_CHAIN_ERROR));
    assert!(extra_strict_no_ks_err.has_strict_warning(STRICT_UNSIGNED_ENTRY));
    let _ = stdout_buffer.take_string().await;
    Ok(())
}

async fn verify_ec_and_jks_signing(
    jarsigner: &JarSigner,
    unsigned_jar: &Path,
    ec_p12: &Path,
    ec_signed_jar: &Path,
    rsa_jks: &Path,
    jks_signed_jar: &Path,
) -> Result<(), Box<dyn Error>> {
    // Sign and verify with PKCS12 + EC key.
    jarsigner
        .sign(
            &SignOptions::new(unsigned_jar, "eckey")
                .keystore(ec_p12)
                .store_pass("ecstorepass")
                .store_type("PKCS12")
                .sig_file("MYEC")
                .signed_jar(ec_signed_jar)
                .digest_alg("SHA-256")
                .sig_alg("SHA256withECDSA"),
        )
        .await?;
    let ec_entries: Vec<String> = list_jar(ec_signed_jar)?
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(ec_entries.contains(&"META-INF/MYEC.SF".to_string()));
    assert!(ec_entries.contains(&"META-INF/MYEC.EC".to_string()));
    jarsigner
        .verify(
            &VerifyOptions::new(ec_signed_jar)
                .keystore(ec_p12)
                .store_pass("ecstorepass")
                .strict(true)
                .alias("eckey"),
        )
        .await?;

    // Sign in-place and verify with JKS keystore (distinct storepass and keypass).
    fs::copy(unsigned_jar, jks_signed_jar)?;
    jarsigner
        .sign(
            &SignOptions::new(jks_signed_jar, "jkskey")
                .keystore(rsa_jks)
                .store_pass("jksstorepass")
                .store_type("JKS")
                .key_pass("jkskeypass"),
        )
        .await?;
    jarsigner
        .verify(
            &VerifyOptions::new(jks_signed_jar)
                .keystore(rsa_jks)
                .store_pass("jksstorepass")
                .store_type("JKS")
                .strict(true)
                .alias("jkskey"),
        )
        .await?;
    Ok(())
}

async fn verify_openjdk_25_interop(
    jarsigner: &JarSigner,
    openjdk_jarsigner: &Path,
    temp_dir: &Path,
    unsigned_jar: &Path,
    signed_cases: &[(&Path, &Path, &str, &str, &str)],
) -> Result<(), Box<dyn Error>> {
    // Verify Ristretto-signed JARs with OpenJDK 25 jarsigner.
    for (jar_path, ks_path, store_pass, store_type, alias) in signed_cases {
        let jdk_verify = Command::new(openjdk_jarsigner)
            .args([
                "-verify",
                "-strict",
                "-storetype",
                store_type,
                "-storepass",
                store_pass,
                "-keystore",
            ])
            .arg(ks_path)
            .arg(jar_path)
            .arg(alias)
            .output()?;
        assert_eq!(
            Some(0),
            jdk_verify.status.code(),
            "OpenJDK 25 failed to verify Ristretto-signed JAR ({alias}):\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&jdk_verify.stdout),
            String::from_utf8_lossy(&jdk_verify.stderr)
        );
    }

    // Sign fresh JARs with OpenJDK 25 jarsigner (RSA and EC), then verify with Ristretto.
    for (idx, (_, ks_path, store_pass, store_type, alias)) in
        signed_cases.iter().take(2).enumerate()
    {
        let jdk_signed = temp_dir.join(format!("jdk-signed-{idx}.jar"));
        let jdk_sign = Command::new(openjdk_jarsigner)
            .args([
                "-storetype",
                store_type,
                "-storepass",
                store_pass,
                "-keystore",
            ])
            .arg(ks_path)
            .arg("-signedjar")
            .arg(&jdk_signed)
            .arg(unsigned_jar)
            .arg(alias)
            .output()?;
        assert_eq!(Some(0), jdk_sign.status.code());

        jarsigner
            .verify(
                &VerifyOptions::new(&jdk_signed)
                    .keystore(ks_path)
                    .store_pass(*store_pass)
                    .store_type(*store_type)
                    .strict(true)
                    .alias(*alias),
            )
            .await?;
    }
    Ok(())
}

fn create_test_keystores(
    keytool: &Path,
    dir: &Path,
) -> Result<(PathBuf, PathBuf, PathBuf), Box<dyn Error>> {
    let rsa_p12 = dir.join("rsa.p12");
    generate_keystore(
        keytool,
        &KeystoreSpec {
            path: &rsa_p12,
            store_type: "PKCS12",
            alias: "rsakey",
            key_alg: "RSA",
            key_size: "2048",
            dname: "CN=Ristretto RSA Test, OU=Security, O=Ristretto, C=US",
            store_pass: "changeit",
            key_pass: "changeit",
        },
    )?;

    let ec_p12 = dir.join("ec.p12");
    generate_keystore(
        keytool,
        &KeystoreSpec {
            path: &ec_p12,
            store_type: "PKCS12",
            alias: "eckey",
            key_alg: "EC",
            key_size: "256",
            dname: "CN=Ristretto EC Test, OU=Security, O=Ristretto, C=US",
            store_pass: "ecstorepass",
            key_pass: "ecstorepass",
        },
    )?;

    let rsa_jks = dir.join("rsa.jks");
    generate_keystore(
        keytool,
        &KeystoreSpec {
            path: &rsa_jks,
            store_type: "JKS",
            alias: "jkskey",
            key_alg: "RSA",
            key_size: "2048",
            dname: "CN=Ristretto JKS Test, OU=Security, O=Ristretto, C=US",
            store_pass: "jksstorepass",
            key_pass: "jkskeypass",
        },
    )?;

    Ok((rsa_p12, ec_p12, rsa_jks))
}

#[tokio::test]
async fn test_sign_verify_tamper_and_openjdk_interop() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let keytool = resolve_keytool(DEFAULT_JAVA_VERSION).await?;
    let (rsa_p12, ec_p12, rsa_jks) = create_test_keystores(&keytool, temp_dir.path())?;

    let unsigned_jar = temp_dir.path().join("unsigned.jar");
    create_sample_jar(&unsigned_jar)?;

    let stdout_buffer = SharedBuffer::new();
    let stderr_buffer = SharedBuffer::new();
    let mut builder = ConfigurationBuilder::new()
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .stderr(Arc::new(Mutex::new(stderr_buffer.clone())));
    if cfg!(target_os = "windows") {
        builder = builder.interpreted(true);
    }
    let jarsigner = JarSigner::new(builder.build()?).await?;
    assert!(jarsigner.java_major_version() >= JAVA_25.java());

    let rsa_signed_jar = temp_dir.path().join("rsa-signed.jar");
    verify_rsa_signing_and_strict_checks(
        &jarsigner,
        &stdout_buffer,
        &stderr_buffer,
        &unsigned_jar,
        &rsa_p12,
        &rsa_signed_jar,
    )
    .await?;

    verify_tamper_detection(
        &jarsigner,
        &stdout_buffer,
        &stderr_buffer,
        temp_dir.path(),
        &rsa_signed_jar,
    )
    .await?;

    verify_unsigned_entry_detection(
        &jarsigner,
        &stdout_buffer,
        &stderr_buffer,
        temp_dir.path(),
        &rsa_p12,
        &rsa_signed_jar,
    )
    .await?;

    let ec_signed_jar = temp_dir.path().join("ec-signed.jar");
    let jks_signed_jar = temp_dir.path().join("jks-signed.jar");
    verify_ec_and_jks_signing(
        &jarsigner,
        &unsigned_jar,
        &ec_p12,
        &ec_signed_jar,
        &rsa_jks,
        &jks_signed_jar,
    )
    .await?;

    if let Some(openjdk_jarsigner) = local_openjdk_25_jarsigner() {
        verify_openjdk_25_interop(
            &jarsigner,
            &openjdk_jarsigner,
            temp_dir.path(),
            &unsigned_jar,
            &[
                (&rsa_signed_jar, &rsa_p12, "changeit", "PKCS12", "rsakey"),
                (&ec_signed_jar, &ec_p12, "ecstorepass", "PKCS12", "eckey"),
                (&jks_signed_jar, &rsa_jks, "jksstorepass", "JKS", "jkskey"),
            ],
        )
        .await?;
    }

    jarsigner.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_help_version_vm_options_and_error_exit_codes() -> Result<(), Box<dyn Error>> {
    let stdout_buffer = SharedBuffer::new();
    let stderr_buffer = SharedBuffer::new();

    let parsed = split_vm_options(&["-J-Duser.language=en", "-J-Xmx256m", "-version"])?;
    assert_eq!(vec!["-version"], parsed.tool_arguments);

    let mut builder = ConfigurationBuilder::new()
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .stderr(Arc::new(Mutex::new(stderr_buffer.clone())));
    if cfg!(target_os = "windows") {
        builder = builder.interpreted(true);
    }
    builder = apply_vm_options(builder, &parsed.vm_options)?;
    let jarsigner = JarSigner::new(builder.build()?).await?;

    jarsigner.execute(&["-version"]).await?;
    let version_out = stdout_buffer.take_string().await;
    assert!(
        version_out.contains("jarsigner"),
        "expected jarsigner version in stdout, got: {version_out:?}"
    );
    let _ = stderr_buffer.take_string().await;

    for help_args in [
        &["-help"][..],
        &["-?"][..],
        &["-h"][..],
        &["--help"][..],
        &[][..],
    ] {
        jarsigner.execute(help_args).await?;
        let help_out = stdout_buffer.take_string().await;
        assert!(
            help_out.contains("Usage: jarsigner"),
            "expected usage for {help_args:?}, got: {help_out:?}"
        );
        let _ = stderr_buffer.take_string().await;
    }

    let invalid_err = expect_jarsigner_err(
        jarsigner.execute(&["-not-a-valid-jarsigner-flag"]).await,
        "invalid option must fail",
    )?;
    assert!(matches!(invalid_err, JarSignerError::Failed));
    assert_eq!(1, invalid_err.exit_code());
    let invalid_out = format!(
        "{}{}",
        stdout_buffer.take_string().await,
        stderr_buffer.take_string().await
    );
    assert!(
        invalid_out.contains("Illegal option"),
        "expected Illegal option, got: {invalid_out:?}"
    );

    let missing_err = expect_jarsigner_err(
        jarsigner
            .verify(&VerifyOptions::new("/nonexistent/path/missing.jar"))
            .await,
        "missing JAR must fail",
    )?;
    assert!(matches!(missing_err, JarSignerError::Failed));
    assert_eq!(1, missing_err.exit_code());
    let _ = stdout_buffer.take_string().await;
    let _ = stderr_buffer.take_string().await;

    jarsigner.execute(&["-version"]).await?;
    let after_err_out = stdout_buffer.take_string().await;
    assert!(after_err_out.contains("jarsigner"));

    jarsigner.shutdown().await?;
    Ok(())
}

async fn verify_jarsigner_on_java_version(
    java_version: &str,
    expected_major: u16,
    key_alg: &str,
    key_size: &str,
) -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let keytool = resolve_keytool(java_version).await?;
    let keystore_path = temp_dir.path().join("store.jks");
    generate_keystore(
        &keytool,
        &KeystoreSpec {
            path: &keystore_path,
            store_type: "JKS",
            alias: "testkey",
            key_alg,
            key_size,
            dname: "CN=CrossJDK Test, O=Ristretto, C=US",
            store_pass: "changeit",
            key_pass: "changeit",
        },
    )?;

    let unsigned_jar = temp_dir.path().join("app.jar");
    create_sample_jar(&unsigned_jar)?;
    let signed_jar = temp_dir.path().join("app-signed.jar");

    let stdout_buffer = SharedBuffer::new();
    let config = ConfigurationBuilder::new()
        .java_version(java_version)
        .interpreted(true)
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .build()?;
    let jarsigner = JarSigner::new(config).await?;
    assert_eq!(expected_major, jarsigner.java_major_version());

    // Invoke -help first (calls System.exit(0) on Java 8-21) to prove reuse across exit.
    jarsigner.execute(&["-help"]).await?;
    let help_out = stdout_buffer.take_string().await;
    assert!(
        help_out.contains("Usage: jarsigner"),
        "JDK {expected_major} -help output: {help_out:?}"
    );

    // Invoke an invalid option (calls System.exit(1) on Java 8-21), then continue reusing.
    let bad_err = expect_jarsigner_err(
        jarsigner.execute(&["-unknown-flag"]).await,
        "unknown flag must fail",
    )?;
    assert!(matches!(bad_err, JarSignerError::Failed));
    let _ = stdout_buffer.take_string().await;

    jarsigner
        .sign(
            &SignOptions::new(&unsigned_jar, "testkey")
                .keystore(&keystore_path)
                .store_pass("changeit")
                .store_type("JKS")
                .key_pass("changeit")
                .signed_jar(&signed_jar),
        )
        .await?;
    let sign_out = stdout_buffer.take_string().await;
    assert!(
        sign_out.contains("jar signed."),
        "JDK {expected_major} sign output: {sign_out:?}"
    );

    jarsigner
        .verify(
            &VerifyOptions::new(&signed_jar)
                .keystore(&keystore_path)
                .store_pass("changeit")
                .store_type("JKS")
                .strict(true)
                .alias("testkey"),
        )
        .await?;
    let verify_out = stdout_buffer.take_string().await;
    assert!(
        verify_out.contains("jar verified."),
        "JDK {expected_major} verify output: {verify_out:?}"
    );

    jarsigner.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_java_8_tools_jar_sign_verify_and_reuse() -> Result<(), Box<dyn Error>> {
    verify_jarsigner_on_java_version(JAVA_8_VERSION, 8, "EC", "256").await
}

#[tokio::test]
async fn test_java_11_sign_verify_and_reuse() -> Result<(), Box<dyn Error>> {
    verify_jarsigner_on_java_version(JAVA_11_VERSION, 11, "EC", "256").await
}

#[tokio::test]
async fn test_java_17_sign_verify_and_reuse() -> Result<(), Box<dyn Error>> {
    verify_jarsigner_on_java_version(JAVA_17_VERSION, 17, "EC", "256").await
}

#[tokio::test]
async fn test_java_21_sign_verify_and_reuse() -> Result<(), Box<dyn Error>> {
    verify_jarsigner_on_java_version(JAVA_21_VERSION, 21, "EC", "256").await
}
