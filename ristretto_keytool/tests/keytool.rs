//! Integration tests for the `ristretto_keytool` Rust library API and `OpenJDK` 25 differential
//! parity & cross-interoperability checks.

#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions inside Result-returning async tests"
)]

use ristretto_classfile::JAVA_25;
use ristretto_classloader::JAVA_8_VERSION;
use ristretto_keytool::{
    ConfigurationBuilder, KeyTool, KeyToolError, KeyToolOptions, apply_vm_options, split_vm_options,
};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt::Debug;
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

    async fn take_bytes(&self) -> Vec<u8> {
        let mut guard = self.bytes.lock().await;
        std::mem::take(&mut *guard)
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

struct TestHarness<'a> {
    keytool: &'a KeyTool,
    stdout: &'a SharedBuffer,
    stderr: &'a SharedBuffer,
}

impl TestHarness<'_> {
    async fn run_ok(
        &self,
        label: &str,
        options: &KeyToolOptions,
    ) -> Result<(String, String), Box<dyn Error>> {
        let result = self.keytool.execute_with_options(options).await;
        let out = self.stdout.take_string().await;
        let err = self.stderr.take_string().await;
        if let Err(error) = result {
            return Err(
                format!("step '{label}' failed: {error}\nstdout:\n{out}\nstderr:\n{err}").into(),
            );
        }
        Ok((out, err))
    }

    async fn run_err_args<S>(
        &self,
        label: &str,
        args: &[S],
    ) -> Result<(KeyToolError, String, String), Box<dyn Error>>
    where
        S: AsRef<OsStr> + Debug,
    {
        let result = self.keytool.execute(args).await;
        let out = self.stdout.take_string().await;
        let err = self.stderr.take_string().await;
        match result {
            Ok(()) => Err(format!(
                "step '{label}' unexpectedly succeeded\nstdout:\n{out}\nstderr:\n{err}"
            )
            .into()),
            Err(error) => Ok((error, out, err)),
        }
    }

    async fn run_err_options(
        &self,
        label: &str,
        options: &KeyToolOptions,
    ) -> Result<(KeyToolError, String, String), Box<dyn Error>> {
        let args = options.to_arguments();
        self.run_err_args(label, &args).await
    }
}

struct LifecyclePaths {
    temp_dir: PathBuf,
    p12_path: PathBuf,
    jks_path: PathBuf,
    truststore_path: PathBuf,
    ca_pem: PathBuf,
    ca_der: PathBuf,
}

fn local_openjdk_25_keytool() -> Option<PathBuf> {
    ristretto_test_util::jdk::find_openjdk_25_tool("keytool")
}

fn extract_sha256_fingerprint(output: &str) -> Result<String, Box<dyn Error>> {
    output
        .lines()
        .find_map(|line| {
            let trimmed = line.trim();
            trimmed
                .strip_prefix("SHA256:")
                .or_else(|| trimmed.strip_prefix("Certificate fingerprint (SHA-256):"))
                .map(|value| value.trim().to_string())
        })
        .ok_or_else(|| format!("missing SHA-256 fingerprint in output:\n{output}").into())
}

async fn verify_help_version_and_showinfo(harness: &TestHarness<'_>) -> Result<(), Box<dyn Error>> {
    let (version_out, _) = harness
        .run_ok("version", &KeyToolOptions::version())
        .await?;
    assert!(
        version_out.trim().starts_with("keytool "),
        "unexpected -version output: {version_out:?}"
    );

    for help_args in [
        &["-help"][..],
        &["-?"][..],
        &["-h"][..],
        &["--help"][..],
        &[][..],
    ] {
        harness.keytool.execute(help_args).await?;
        let help_err = harness.stderr.take_string().await;
        assert!(
            help_err.contains("Key and Certificate Management Tool"),
            "expected usage banner for {help_args:?}, got: {help_err:?}"
        );
        assert!(help_err.contains("-genkeypair"));
        let _ = harness.stdout.take_string().await;
    }

    harness.keytool.execute(&["-genkeypair", "--help"]).await?;
    let genkeypair_help = harness.stderr.take_string().await;
    assert!(genkeypair_help.contains("keytool -genkeypair"));
    assert!(genkeypair_help.contains("-keyalg"));
    let _ = harness.stdout.take_string().await;

    let (showinfo_out, _) = harness
        .run_ok("showinfo-tls", &KeyToolOptions::showinfo().tls(true))
        .await?;
    assert!(
        showinfo_out.contains("Enabled Protocols"),
        "expected TLS protocols in -showinfo -tls output: {showinfo_out:?}"
    );
    assert!(showinfo_out.contains("Enabled Cipher Suites"));
    Ok(())
}

async fn verify_errors_and_reuse(harness: &TestHarness<'_>) -> Result<(), Box<dyn Error>> {
    let (bad_flag, _, bad_flag_err) = harness
        .run_err_args("illegal-option", &["-not-a-valid-keytool-option"])
        .await?;
    assert!(matches!(bad_flag, KeyToolError::Error));
    assert_eq!(1, bad_flag.exit_code());
    assert!(
        bad_flag_err.contains("Illegal option"),
        "expected Illegal option diagnostic, got: {bad_flag_err:?}"
    );

    let (missing_ks, missing_out, _) = harness
        .run_err_options(
            "missing-keystore",
            &KeyToolOptions::list()
                .keystore("/nonexistent/missing-keystore.p12")
                .storepass("changeit"),
        )
        .await?;
    assert!(matches!(missing_ks, KeyToolError::Error));
    assert_eq!(1, missing_ks.exit_code());
    assert!(
        missing_out.contains("keytool error:"),
        "expected keytool error message, got: {missing_out:?}"
    );

    let (debug_err, debug_stdout, debug_stderr) = harness
        .run_err_args(
            "debug-error",
            &[
                "-debug",
                "-list",
                "-keystore",
                "/nonexistent/debug-missing.p12",
                "-storepass",
                "changeit",
            ],
        )
        .await?;
    assert!(matches!(debug_err, KeyToolError::Error));
    assert_eq!(1, debug_err.exit_code());
    assert!(debug_stdout.contains("keytool error:"));
    assert!(
        debug_stderr.contains("Keystore file does not exist"),
        "expected exception trace on stderr, got: {debug_stderr:?}"
    );

    let (reuse_version, _) = harness
        .run_ok("reuse-version", &KeyToolOptions::version())
        .await?;
    assert!(reuse_version.trim().starts_with("keytool "));
    Ok(())
}

#[tokio::test]
async fn test_help_version_showinfo_errors_and_vm_reuse() -> Result<(), Box<dyn Error>> {
    let stdout_buffer = SharedBuffer::new();
    let stderr_buffer = SharedBuffer::new();

    let parsed = split_vm_options(&[
        "-J-Duser.language=en",
        "-J-Dristretto.keytool.test=ok",
        "-J-Xmx256m",
        "-version",
    ])?;
    assert_eq!(vec!["-version"], parsed.tool_arguments);

    let mut builder = ConfigurationBuilder::new()
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .stderr(Arc::new(Mutex::new(stderr_buffer.clone())));
    if cfg!(target_os = "windows") {
        builder = builder.interpreted(true);
    }
    builder = apply_vm_options(builder, &parsed.vm_options)?;
    let keytool = KeyTool::new(builder.build()?).await?;
    assert!(keytool.java_major_version() >= JAVA_25.java());
    assert_ne!(keytool.java_version(), "");

    let harness = TestHarness {
        keytool: &keytool,
        stdout: &stdout_buffer,
        stderr: &stderr_buffer,
    };
    verify_help_version_and_showinfo(&harness).await?;
    verify_errors_and_reuse(&harness).await?;

    keytool.shutdown().await?;
    Ok(())
}

async fn verify_keypair_generation_and_listing(
    harness: &TestHarness<'_>,
    paths: &LifecyclePaths,
) -> Result<(), Box<dyn Error>> {
    let _ = harness
        .run_ok(
            "genkeypair-rsa",
            &KeyToolOptions::genkeypair()
                .alias("rootca")
                .keyalg("RSA")
                .keysize(1024)
                .sigalg("SHA256withRSA")
                .dname("CN=Ristretto Test CA, O=Ristretto, C=US")
                .validity(365)
                .ext("bc:c=ca:true")
                .keystore(&paths.p12_path)
                .storetype("PKCS12")
                .storepass("changeit"),
        )
        .await?;
    assert!(paths.p12_path.is_file());

    let _ = harness
        .run_ok(
            "genkeypair-ec",
            &KeyToolOptions::genkeypair()
                .alias("leaf")
                .keyalg("EC")
                .groupname("secp256r1")
                .dname("CN=leaf.example.com, O=Ristretto, C=US")
                .validity(90)
                .keystore(&paths.p12_path)
                .storetype("PKCS12")
                .storepass("changeit"),
        )
        .await?;

    let (list_out, _) = harness
        .run_ok(
            "list",
            &KeyToolOptions::list()
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(list_out.contains("Keystore type: PKCS12"));
    assert!(list_out.contains("Your keystore contains 2 entries"));
    assert!(list_out.contains("rootca"));
    assert!(list_out.contains("leaf"));

    let (list_v_out, _) = harness
        .run_ok(
            "list-v",
            &KeyToolOptions::list()
                .verbose(true)
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(list_v_out.contains("CN=Ristretto Test CA"));
    assert!(list_v_out.contains("CN=leaf.example.com"));
    assert!(list_v_out.contains("SHA256withRSA"));
    assert!(list_v_out.contains("withECDSA"));

    let (list_rfc_out, _) = harness
        .run_ok(
            "list-rfc",
            &KeyToolOptions::list()
                .rfc(true)
                .alias("rootca")
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(list_rfc_out.contains("-----BEGIN CERTIFICATE-----"));
    assert!(list_rfc_out.contains("-----END CERTIFICATE-----"));
    Ok(())
}

async fn verify_cert_export_and_print(
    harness: &TestHarness<'_>,
    paths: &LifecyclePaths,
) -> Result<String, Box<dyn Error>> {
    let _ = harness
        .run_ok(
            "exportcert-pem",
            &KeyToolOptions::exportcert()
                .alias("rootca")
                .rfc(true)
                .file(&paths.ca_pem)
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(fs::read_to_string(&paths.ca_pem)?.contains("-----BEGIN CERTIFICATE-----"));

    let _ = harness
        .run_ok(
            "exportcert-der",
            &KeyToolOptions::exportcert()
                .alias("rootca")
                .file(&paths.ca_der)
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    let ca_der_bytes = fs::read(&paths.ca_der)?;
    assert_eq!(
        Some(&0x30),
        ca_der_bytes.first(),
        "DER X.509 cert must begin with ASN.1 SEQUENCE tag"
    );

    harness
        .keytool
        .execute_with_options(
            &KeyToolOptions::exportcert()
                .alias("rootca")
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    let stdout_der_bytes = harness.stdout.take_bytes().await;
    let _ = harness.stderr.take_string().await;
    assert_eq!(ca_der_bytes, stdout_der_bytes);

    let (printcert_out, _) = harness
        .run_ok(
            "printcert",
            &KeyToolOptions::printcert().file(&paths.ca_pem),
        )
        .await?;
    assert!(printcert_out.contains("CN=Ristretto Test CA"));
    extract_sha256_fingerprint(&printcert_out)
}

async fn verify_csr_gencert_and_import(
    harness: &TestHarness<'_>,
    paths: &LifecyclePaths,
) -> Result<(), Box<dyn Error>> {
    let leaf_csr = paths.temp_dir.join("leaf.csr");
    let leaf_signed_pem = paths.temp_dir.join("leaf-signed.pem");

    let _ = harness
        .run_ok(
            "certreq",
            &KeyToolOptions::certreq()
                .alias("leaf")
                .file(&leaf_csr)
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(fs::read_to_string(&leaf_csr)?.contains("-----BEGIN NEW CERTIFICATE REQUEST-----"));

    let (printcsr_out, _) = harness
        .run_ok(
            "printcertreq",
            &KeyToolOptions::printcertreq().file(&leaf_csr),
        )
        .await?;
    assert!(printcsr_out.contains("CN=leaf.example.com"));
    assert!(printcsr_out.contains("PKCS #10 Certificate Request"));

    let _ = harness
        .run_ok(
            "gencert",
            &KeyToolOptions::gencert()
                .alias("rootca")
                .infile(&leaf_csr)
                .outfile(&leaf_signed_pem)
                .rfc(true)
                .validity(180)
                .ext("SAN=dns:leaf.example.com")
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(fs::read_to_string(&leaf_signed_pem)?.contains("-----BEGIN CERTIFICATE-----"));

    let (signed_cert_out, _) = harness
        .run_ok(
            "printcert-signed",
            &KeyToolOptions::printcert().file(&leaf_signed_pem),
        )
        .await?;
    assert!(signed_cert_out.contains("Owner: CN=leaf.example.com"));
    assert!(signed_cert_out.contains("Issuer: CN=Ristretto Test CA"));
    assert!(signed_cert_out.contains("DNSName: leaf.example.com"));

    let _ = harness
        .run_ok(
            "importcert-truststore",
            &KeyToolOptions::importcert()
                .alias("rootca")
                .file(&paths.ca_pem)
                .noprompt(true)
                .keystore(&paths.truststore_path)
                .storetype("PKCS12")
                .storepass("trustpass"),
        )
        .await?;

    let _ = harness
        .run_ok(
            "importcert-reply",
            &KeyToolOptions::importcert()
                .alias("leaf")
                .file(&leaf_signed_pem)
                .noprompt(true)
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    Ok(())
}

async fn verify_entry_and_password_mutations(
    harness: &TestHarness<'_>,
    paths: &LifecyclePaths,
) -> Result<(), Box<dyn Error>> {
    let _ = harness
        .run_ok(
            "genseckey",
            &KeyToolOptions::genseckey()
                .alias("aeskey")
                .keyalg("AES")
                .keysize(256)
                .keystore(&paths.p12_path)
                .storetype("PKCS12")
                .storepass("changeit"),
        )
        .await?;
    let _ = harness
        .run_ok(
            "changealias",
            &KeyToolOptions::changealias()
                .alias("aeskey")
                .destalias("aeskey-renamed")
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    let _ = harness
        .run_ok(
            "delete",
            &KeyToolOptions::delete()
                .alias("aeskey-renamed")
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    let _ = harness
        .run_ok(
            "storepasswd",
            &KeyToolOptions::storepasswd()
                .storepass("changeit")
                .new_password("newstorepass")
                .keystore(&paths.p12_path),
        )
        .await?;

    let (old_pass_err, _, _) = harness
        .run_err_options(
            "old-password-rejected",
            &KeyToolOptions::list()
                .keystore(&paths.p12_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(matches!(old_pass_err, KeyToolError::Error));

    let (updated_list, _) = harness
        .run_ok(
            "list-newpass",
            &KeyToolOptions::list()
                .keystore(&paths.p12_path)
                .storepass("newstorepass"),
        )
        .await?;
    assert!(updated_list.contains("Your keystore contains 2 entries"));
    assert!(!updated_list.contains("aeskey-renamed"));
    Ok(())
}

async fn verify_jks_importkeystore_and_conf(
    harness: &TestHarness<'_>,
    paths: &LifecyclePaths,
) -> Result<(), Box<dyn Error>> {
    let imported_p12 = paths.temp_dir.join("imported.p12");

    let _ = harness
        .run_ok(
            "genkeypair-jks",
            &KeyToolOptions::genkeypair()
                .alias("jkskey")
                .keyalg("EC")
                .keysize(256)
                .dname("CN=jks.example.com, O=Ristretto")
                .keystore(&paths.jks_path)
                .storetype("JKS")
                .storepass("jkspass")
                .keypass("oldkeypass"),
        )
        .await?;
    let _ = harness
        .run_ok(
            "keypasswd",
            &KeyToolOptions::keypasswd()
                .alias("jkskey")
                .keystore(&paths.jks_path)
                .storetype("JKS")
                .storepass("jkspass")
                .keypass("oldkeypass")
                .new_password("newkeypass"),
        )
        .await?;
    let _ = harness
        .run_ok(
            "importkeystore",
            &KeyToolOptions::importkeystore()
                .srckeystore(&paths.jks_path)
                .srcstoretype("JKS")
                .srcstorepass("jkspass")
                .srcalias("jkskey")
                .destkeystore(&imported_p12)
                .deststoretype("PKCS12")
                .deststorepass("destpass")
                .destalias("migrated")
                .extra_arguments(["-srckeypass", "newkeypass"]),
        )
        .await?;
    let (imported_list, _) = harness
        .run_ok(
            "list-imported",
            &KeyToolOptions::list()
                .keystore(&imported_p12)
                .storepass("destpass"),
        )
        .await?;
    assert!(imported_list.contains("migrated"));

    let conf_ks = paths.temp_dir.join("from-conf.p12");
    let conf_file = paths.temp_dir.join("keytool.conf");
    fs::write(
        &conf_file,
        format!(
            "keytool.all = -keystore {} -storepass confpass -storetype PKCS12\n\
             keytool.genkeypair = -keyalg EC -groupname secp256r1 -dname \"CN=conf.example.com\"\n",
            conf_ks.to_string_lossy().replace('\\', "\\\\")
        ),
    )?;
    let _ = harness
        .run_ok(
            "conf-genkeypair",
            &KeyToolOptions::genkeypair()
                .conf(&conf_file)
                .alias("confentry"),
        )
        .await?;
    let (conf_list, _) = harness
        .run_ok("conf-list", &KeyToolOptions::list().conf(&conf_file))
        .await?;
    assert!(conf_list.contains("confentry"));
    Ok(())
}

fn verify_openjdk_reads_ristretto(
    openjdk_keytool: &Path,
    paths: &LifecyclePaths,
    ca_fingerprint: &str,
) -> Result<(), Box<dyn Error>> {
    let jdk_list = Command::new(openjdk_keytool)
        .args(["-J-Duser.language=en", "-list", "-v", "-keystore"])
        .arg(&paths.p12_path)
        .args(["-storepass", "newstorepass"])
        .output()?;
    assert_eq!(
        Some(0),
        jdk_list.status.code(),
        "OpenJDK keytool failed to list Ristretto PKCS12:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&jdk_list.stdout),
        String::from_utf8_lossy(&jdk_list.stderr)
    );
    let jdk_list_text = String::from_utf8_lossy(&jdk_list.stdout);
    assert!(jdk_list_text.contains("Alias name: rootca"));
    assert!(jdk_list_text.contains("Alias name: leaf"));
    assert!(jdk_list_text.contains("Certificate chain length: 2"));

    let jdk_printcert = Command::new(openjdk_keytool)
        .args(["-J-Duser.language=en", "-printcert", "-file"])
        .arg(&paths.ca_der)
        .output()?;
    assert_eq!(Some(0), jdk_printcert.status.code());
    let jdk_ca_fp = extract_sha256_fingerprint(&String::from_utf8_lossy(&jdk_printcert.stdout))?;
    assert_eq!(
        ca_fingerprint, jdk_ca_fp,
        "SHA-256 fingerprint must match between Ristretto and OpenJDK 25"
    );

    let jdk_jks_list = Command::new(openjdk_keytool)
        .args(["-J-Duser.language=en", "-list", "-keystore"])
        .arg(&paths.jks_path)
        .args(["-storetype", "JKS", "-storepass", "jkspass"])
        .output()?;
    assert_eq!(Some(0), jdk_jks_list.status.code());
    assert!(String::from_utf8_lossy(&jdk_jks_list.stdout).contains("jkskey"));
    Ok(())
}

async fn verify_ristretto_reads_openjdk(
    harness: &TestHarness<'_>,
    openjdk_keytool: &Path,
    paths: &LifecyclePaths,
) -> Result<(), Box<dyn Error>> {
    let openjdk_p12_path = paths.temp_dir.join("openjdk-created.p12");
    let jdk_cert_pem = paths.temp_dir.join("openjdk-exported.pem");
    let ristretto_cert_pem = paths.temp_dir.join("ristretto-exported.pem");
    let jdk_gen = Command::new(openjdk_keytool)
        .args([
            "-J-Duser.language=en",
            "-J-Dkeystore.pkcs12.certPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.keyPbeIterationCount=100",
            "-J-Dkeystore.pkcs12.macIterationCount=100",
            "-genkeypair",
            "-alias",
            "jdkentry",
            "-keyalg",
            "RSA",
            "-keysize",
            "2048",
            "-dname",
            "CN=openjdk.example.com, O=OpenJDK",
            "-storetype",
            "PKCS12",
            "-storepass",
            "jdkstorepass",
            "-keystore",
        ])
        .arg(&openjdk_p12_path)
        .output()?;
    assert_eq!(Some(0), jdk_gen.status.code());

    let jdk_export = Command::new(openjdk_keytool)
        .args([
            "-exportcert",
            "-rfc",
            "-alias",
            "jdkentry",
            "-storepass",
            "jdkstorepass",
            "-keystore",
        ])
        .arg(&openjdk_p12_path)
        .arg("-file")
        .arg(&jdk_cert_pem)
        .output()?;
    assert_eq!(Some(0), jdk_export.status.code());

    let (ristretto_read_jdk, _) = harness
        .run_ok(
            "openjdk-p12-list",
            &KeyToolOptions::list()
                .verbose(true)
                .keystore(&openjdk_p12_path)
                .storepass("jdkstorepass"),
        )
        .await?;
    assert!(ristretto_read_jdk.contains("Alias name: jdkentry"));
    assert!(ristretto_read_jdk.contains("CN=openjdk.example.com"));

    let _ = harness
        .run_ok(
            "openjdk-p12-export",
            &KeyToolOptions::exportcert()
                .rfc(true)
                .alias("jdkentry")
                .keystore(&openjdk_p12_path)
                .storepass("jdkstorepass")
                .file(&ristretto_cert_pem),
        )
        .await?;
    assert_eq!(
        fs::read_to_string(&jdk_cert_pem)?,
        fs::read_to_string(&ristretto_cert_pem)?,
        "PEM certificate exported by Ristretto must match OpenJDK 25 byte-for-byte"
    );

    let (ristretto_print, _) = harness
        .run_ok(
            "openjdk-printcert",
            &KeyToolOptions::printcert().file(&jdk_cert_pem),
        )
        .await?;
    assert!(ristretto_print.contains("Owner: CN=openjdk.example.com, O=OpenJDK"));

    let _ = harness
        .run_ok(
            "openjdk-importcert",
            &KeyToolOptions::importcert()
                .alias("jdkentry")
                .file(&jdk_cert_pem)
                .noprompt(true)
                .keystore(&paths.truststore_path)
                .storepass("trustpass"),
        )
        .await?;

    verify_ristretto_reads_openjdk_jks(harness, openjdk_keytool, paths).await
}

async fn verify_ristretto_reads_openjdk_jks(
    harness: &TestHarness<'_>,
    openjdk_keytool: &Path,
    paths: &LifecyclePaths,
) -> Result<(), Box<dyn Error>> {
    let openjdk_jks_path = paths.temp_dir.join("openjdk-created.jks");
    let jdk_jks_gen = Command::new(openjdk_keytool)
        .args([
            "-J-Duser.language=en",
            "-genkeypair",
            "-alias",
            "jdkjks",
            "-keyalg",
            "EC",
            "-groupname",
            "secp256r1",
            "-dname",
            "CN=openjdk-jks.example.com",
            "-storetype",
            "JKS",
            "-storepass",
            "jdkjkspass",
            "-keypass",
            "jdkjkspass",
            "-keystore",
        ])
        .arg(&openjdk_jks_path)
        .output()?;
    assert_eq!(Some(0), jdk_jks_gen.status.code());

    let (ristretto_read_jks, _) = harness
        .run_ok(
            "openjdk-jks-list",
            &KeyToolOptions::list()
                .verbose(true)
                .keystore(&openjdk_jks_path)
                .storetype("JKS")
                .storepass("jdkjkspass"),
        )
        .await?;
    assert!(ristretto_read_jks.contains("Alias name: jdkjks"));
    assert!(ristretto_read_jks.contains("CN=openjdk-jks.example.com"));
    Ok(())
}

#[tokio::test]
async fn test_full_keystore_and_pki_lifecycle_with_openjdk_interop() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let stdout_buffer = SharedBuffer::new();
    let stderr_buffer = SharedBuffer::new();

    let mut builder = ConfigurationBuilder::new()
        .add_system_property("user.language", "en")
        .add_system_property("keystore.pkcs12.certPbeIterationCount", "100")
        .add_system_property("keystore.pkcs12.keyPbeIterationCount", "100")
        .add_system_property("keystore.pkcs12.macIterationCount", "100")
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .stderr(Arc::new(Mutex::new(stderr_buffer.clone())));
    if cfg!(target_os = "windows") {
        builder = builder.interpreted(true);
    }
    let keytool = KeyTool::new(builder.build()?).await?;

    let paths = LifecyclePaths {
        temp_dir: temp_dir.path().to_path_buf(),
        p12_path: temp_dir.path().join("ca-and-server.p12"),
        jks_path: temp_dir.path().join("legacy.jks"),
        truststore_path: temp_dir.path().join("truststore.p12"),
        ca_pem: temp_dir.path().join("ca.pem"),
        ca_der: temp_dir.path().join("ca.der"),
    };
    let harness = TestHarness {
        keytool: &keytool,
        stdout: &stdout_buffer,
        stderr: &stderr_buffer,
    };

    verify_keypair_generation_and_listing(&harness, &paths).await?;
    let ca_fingerprint = verify_cert_export_and_print(&harness, &paths).await?;
    verify_csr_gencert_and_import(&harness, &paths).await?;
    verify_entry_and_password_mutations(&harness, &paths).await?;
    verify_jks_importkeystore_and_conf(&harness, &paths).await?;

    if let Some(openjdk_keytool) = local_openjdk_25_keytool() {
        verify_openjdk_reads_ristretto(&openjdk_keytool, &paths, &ca_fingerprint)?;
        verify_ristretto_reads_openjdk(&harness, &openjdk_keytool, &paths).await?;
    }

    keytool.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn test_java_8_keytool_interop_and_exit_capture() -> Result<(), Box<dyn Error>> {
    let temp_dir = tempfile::tempdir()?;
    let ks_path = temp_dir.path().join("java8.jks");
    let cert_path = temp_dir.path().join("java8.pem");
    let stdout_buffer = SharedBuffer::new();
    let stderr_buffer = SharedBuffer::new();

    let config = ConfigurationBuilder::new()
        .java_version(JAVA_8_VERSION)
        .interpreted(true)
        .add_system_property("user.language", "en")
        .stdout(Arc::new(Mutex::new(stdout_buffer.clone())))
        .stderr(Arc::new(Mutex::new(stderr_buffer.clone())))
        .build()?;
    let keytool = KeyTool::new(config).await?;
    assert_eq!(8, keytool.java_major_version());

    let harness = TestHarness {
        keytool: &keytool,
        stdout: &stdout_buffer,
        stderr: &stderr_buffer,
    };

    let _ = harness
        .run_ok(
            "java8-genkeypair",
            &KeyToolOptions::genkeypair()
                .alias("java8key")
                .keyalg("RSA")
                .keysize(1024)
                .dname("CN=java8.example.com")
                .keystore(&ks_path)
                .storetype("JKS")
                .storepass("changeit")
                .keypass("changeit"),
        )
        .await?;

    let (list_out, _) = harness
        .run_ok(
            "java8-list",
            &KeyToolOptions::list()
                .keystore(&ks_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(list_out.contains("java8key"), "got: {list_out:?}");

    let _ = harness
        .run_ok(
            "java8-exportcert",
            &KeyToolOptions::exportcert()
                .alias("java8key")
                .rfc(true)
                .file(&cert_path)
                .keystore(&ks_path)
                .storepass("changeit"),
        )
        .await?;
    assert!(fs::read_to_string(&cert_path)?.contains("-----BEGIN CERTIFICATE-----"));

    let (err, _, _) = harness
        .run_err_options(
            "java8-missing-keystore",
            &KeyToolOptions::list()
                .keystore("/nonexistent/java8-missing.jks")
                .storepass("changeit"),
        )
        .await?;
    assert!(matches!(err, KeyToolError::Error));
    assert_eq!(1, err.exit_code());

    keytool.shutdown().await?;
    Ok(())
}
