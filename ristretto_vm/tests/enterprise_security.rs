//! End-to-end integration tests for JAAS OS authentication, Kerberos/GSS-API,
//! OS keystores, PKCS#11 (`SunPKCS11`), NSS `Secmod`, and `SmartCardIO` (`javax.smartcardio`).

#![cfg(not(target_family = "wasm"))]

use ristretto_classloader::{
    ClassPath, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION,
    runtime,
};
use ristretto_vm::{
    ConfigurationBuilder, Error::InternalError, ModuleExport, ModuleOpens, Result, VM,
};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use tempfile::TempDir;
use tokio::sync::Mutex;

struct CompiledMocks {
    _temp_dir: TempDir,
    pkcs11_lib: PathBuf,
    nss_lib: PathBuf,
}

static COMPILED_MOCKS: OnceLock<std::result::Result<CompiledMocks, String>> = OnceLock::new();

fn shared_lib_name(stem: &str) -> String {
    format!(
        "{}{stem}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

fn compile_cdylib(source: &Path, output: &Path) -> std::result::Result<(), String> {
    let rustc = option_env!("RUSTC").unwrap_or("rustc");
    let status = Command::new(rustc)
        .args(["--crate-type=cdylib", "--edition=2024", "-O"])
        .arg(source)
        .arg("-o")
        .arg(output)
        .output()
        .map_err(|err| format!("failed to invoke rustc for {}: {err}", source.display()))?;
    if !status.status.success() {
        let stderr = String::from_utf8_lossy(&status.stderr);
        return Err(format!(
            "rustc failed compiling {}:\n{stderr}",
            source.display()
        ));
    }
    Ok(())
}

fn compiled_mocks() -> Result<&'static CompiledMocks> {
    let entry = COMPILED_MOCKS.get_or_init(|| {
        let temp_dir = TempDir::new().map_err(|err| format!("TempDir failed: {err}"))?;
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("security");

        let pkcs11_lib = temp_dir.path().join(shared_lib_name("mock_pkcs11_base"));
        let nss_lib = temp_dir.path().join(shared_lib_name("mock_nss_base"));

        compile_cdylib(&fixtures.join("mock_pkcs11.rs"), &pkcs11_lib)?;
        compile_cdylib(&fixtures.join("mock_nss.rs"), &nss_lib)?;

        Ok(CompiledMocks {
            _temp_dir: temp_dir,
            pkcs11_lib,
            nss_lib,
        })
    });
    match entry {
        Ok(mocks) => Ok(mocks),
        Err(message) => Err(InternalError(message.clone())),
    }
}

/// Copies a compiled mock library into an isolated per-test directory with a unique filename so
/// parallel tests receive independent OS `dlopen`/`LoadLibrary` module instances.
fn isolated_lib_copy(base_lib: &Path, work_dir: &Path, unique_stem: &str) -> Result<PathBuf> {
    let dest = work_dir.join(shared_lib_name(unique_stem));
    std::fs::copy(base_lib, &dest)?;
    Ok(dest)
}

async fn compile_java_program(
    java_version: &str,
    work_dir: &Path,
    class_name: &str,
    source: &str,
    extra_javac_args: &[&str],
) -> Result<()> {
    let (home, _, _) = runtime::version_class_loader(java_version).await?;
    let source_path = work_dir.join(format!("{class_name}.java"));
    std::fs::write(&source_path, source)?;

    let javac_path = home
        .join("bin")
        .join(format!("javac{}", std::env::consts::EXE_SUFFIX));
    let mut cmd = Command::new(javac_path);
    for variable in [
        "JAVA_TOOL_OPTIONS",
        "JDK_JAVA_OPTIONS",
        "_JAVA_OPTIONS",
        "CLASSPATH",
    ] {
        cmd.env_remove(variable);
    }
    cmd.args(extra_javac_args)
        .arg("-d")
        .arg(work_dir)
        .arg(&source_path);

    let output = cmd
        .output()
        .map_err(|err| InternalError(format!("failed to run javac: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(InternalError(format!(
            "javac failed for {class_name} (Java {java_version}):\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )));
    }
    Ok(())
}

async fn run_java_program(
    java_version: &str,
    work_dir: &Path,
    main_class: &str,
    args: &[&str],
    sys_props: &[(&str, String)],
    opens: &[(&str, &str, &str)],
    exports: &[(&str, &str, &str)],
) -> Result<(String, String)> {
    let stdout_buf = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
    let stderr_buf = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));

    let mut builder = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[work_dir.to_path_buf()]))
        .main_class(main_class)
        .java_version(java_version)
        .stdout(stdout_buf.clone())
        .stderr(stderr_buf.clone());

    for (key, value) in sys_props {
        builder = builder.add_system_property(*key, value.clone());
    }
    for &(source, package, target) in opens {
        builder = builder.add_opens(ModuleOpens::new(source, package, target));
    }
    for &(source, package, target) in exports {
        builder = builder.add_export(ModuleExport::new(source, package, target));
    }

    let vm = VM::new(builder.build()?).await?;
    let invoke_result = vm.invoke_main(args).await;
    let shutdown_result = vm.wait_for_non_daemon_threads().await;

    let stdout = String::from_utf8_lossy(stdout_buf.lock().await.get_ref()).into_owned();
    let stderr = String::from_utf8_lossy(stderr_buf.lock().await.get_ref()).into_owned();
    if let Err(err) = invoke_result {
        let detail = match &err {
            ristretto_vm::Error::Throwable(value) => value.as_object_ref().ok().map_or_else(
                || err.to_string(),
                |object| {
                    let class = object.class().name().to_string();
                    let msg = object
                        .value("detailMessage")
                        .ok()
                        .and_then(|v| v.as_string().ok());
                    match msg {
                        Some(msg) => format!("{class}: {msg}"),
                        None => class,
                    }
                },
            ),
            _ => err.to_string(),
        };
        return Err(InternalError(format!(
            "{main_class} failed (Java {java_version}): {detail}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )));
    }
    shutdown_result?;
    Ok((stdout, stderr))
}

const PKCS11_JAVA_TEST: &str = r#"
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.Key;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.Provider;
import java.security.SecureRandom;
import java.security.Security;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;
import java.util.Arrays;
import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.Mac;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.IvParameterSpec;
import javax.crypto.spec.SecretKeySpec;

public class Pkcs11EndToEndTest {
    private static void check(boolean cond, String msg) {
        if (!cond) {
            throw new AssertionError("Check failed: " + msg);
        }
    }

    public static void main(String[] args) throws Exception {
        try {
            runAll(args);
        } catch (Throwable t) {
            t.printStackTrace(System.err);
            throw t;
        }
    }

    private static void runAll(String[] args) throws Exception {
        String libPath = args[0];
        String customFnLibPath = args.length > 1 ? args[1] : null;
        int major = Integer.parseInt(System.getProperty("java.specification.version").split("\\.")[0]);

        String cfg = "--name = MockP11\nlibrary = " + libPath + "\nslot = 0\n";
        Provider base = Security.getProvider("SunPKCS11");
        check(base != null, "SunPKCS11 base provider must be present");
        Provider p11 = base.configure(cfg);
        check(p11 != null, "SunPKCS11.configure returned null");
        check(!p11.getServices().isEmpty(), "SunPKCS11 should advertise token services");

        // 1. MessageDigest SHA-256 single-shot, multi-part, and clone() (C_GetOperationState/C_SetOperationState)
        byte[] msg = "The quick brown fox jumps over the lazy dog".getBytes(StandardCharsets.UTF_8);
        MessageDigest sunSha = MessageDigest.getInstance("SHA-256", "SUN");
        byte[] expectedDigest = sunSha.digest(msg);

        MessageDigest p11Sha = MessageDigest.getInstance("SHA-256", p11);
        byte[] singleShot = p11Sha.digest(msg);
        check(Arrays.equals(expectedDigest, singleShot), "SHA-256 single-shot mismatch");

        p11Sha.update(msg, 0, 16);
        MessageDigest cloned = (MessageDigest) p11Sha.clone();
        p11Sha.update(msg, 16, msg.length - 16);
        cloned.update(msg, 16, msg.length - 16);
        check(Arrays.equals(expectedDigest, p11Sha.digest()), "SHA-256 multi-part mismatch");
        check(Arrays.equals(expectedDigest, cloned.digest()), "SHA-256 cloned digest mismatch");

        // 2. SecureRandom (C_SeedRandom + C_GenerateRandom)
        SecureRandom rng = SecureRandom.getInstance("PKCS11", p11);
        rng.setSeed(new byte[]{1, 2, 3, 4, 5, 6, 7, 8});
        byte[] r1 = new byte[32];
        byte[] r2 = new byte[32];
        rng.nextBytes(r1);
        rng.nextBytes(r2);
        check(!Arrays.equals(r1, new byte[32]), "RNG output must be non-zero");
        check(!Arrays.equals(r1, r2), "Consecutive RNG outputs must differ");

        // 3. HMAC-SHA256 cross-checked against SunJCE
        byte[] hmacKeyBytes = new byte[32];
        for (int i = 0; i < hmacKeyBytes.length; i++) {
            hmacKeyBytes[i] = (byte) (0x40 + i);
        }
        SecretKeySpec hmacKey = new SecretKeySpec(hmacKeyBytes, "HmacSHA256");
        Mac sunMac = Mac.getInstance("HmacSHA256", "SunJCE");
        sunMac.init(hmacKey);
        byte[] expectedMac = sunMac.doFinal(msg);

        Mac p11Mac = Mac.getInstance("HmacSHA256", p11);
        p11Mac.init(hmacKey);
        p11Mac.update(msg, 0, 10);
        p11Mac.update(msg, 10, msg.length - 10);
        byte[] actualMac = p11Mac.doFinal();
        check(Arrays.equals(expectedMac, actualMac), "HmacSHA256 mismatch");

        // 4. AES KeyGenerator (128 & 256) + AES/CBC/PKCS5Padding (byte[] and DirectByteBuffer)
        KeyGenerator aesGen = KeyGenerator.getInstance("AES", p11);
        aesGen.init(256);
        SecretKey aes256 = aesGen.generateKey();
        check(aes256 != null, "AES-256 key generation failed");

        byte[] iv = new byte[16];
        for (int i = 0; i < iv.length; i++) {
            iv[i] = (byte) (i + 1);
        }
        byte[] plain = "Enterprise PKCS#11 AES-CBC & AES-GCM verification payload!".getBytes(StandardCharsets.UTF_8);

        Cipher cbcEnc = Cipher.getInstance("AES/CBC/PKCS5Padding", p11);
        cbcEnc.init(Cipher.ENCRYPT_MODE, aes256, new IvParameterSpec(iv));
        byte[] cbcCt = cbcEnc.doFinal(plain);

        Cipher cbcDec = Cipher.getInstance("AES/CBC/PKCS5Padding", p11);
        cbcDec.init(Cipher.DECRYPT_MODE, aes256, new IvParameterSpec(iv));
        byte[] cbcPt = cbcDec.doFinal(cbcCt);
        check(Arrays.equals(plain, cbcPt), "AES/CBC/PKCS5Padding round-trip mismatch");

        // Cross-verify AES/CBC with SunJCE using an explicit AES-128 key
        byte[] rawAesKey = new byte[16];
        for (int i = 0; i < rawAesKey.length; i++) {
            rawAesKey[i] = (byte) (0xA0 + i);
        }
        SecretKeySpec aes128 = new SecretKeySpec(rawAesKey, "AES");
        cbcEnc.init(Cipher.ENCRYPT_MODE, aes128, new IvParameterSpec(iv));
        byte[] p11Cbc = cbcEnc.doFinal(plain);
        Cipher sunCbc = Cipher.getInstance("AES/CBC/PKCS5Padding", "SunJCE");
        sunCbc.init(Cipher.DECRYPT_MODE, aes128, new IvParameterSpec(iv));
        check(Arrays.equals(plain, sunCbc.doFinal(p11Cbc)), "AES/CBC SunJCE cross-decrypt mismatch");

        // 5. AES/GCM/NoPadding with AAD: byte[], DirectByteBuffer, SunJCE cross-check, and tamper reject
        byte[] nonce = new byte[12];
        for (int i = 0; i < nonce.length; i++) {
            nonce[i] = (byte) (0x20 + i);
        }
        byte[] aad = "associated-header".getBytes(StandardCharsets.UTF_8);

        Cipher gcmEnc = Cipher.getInstance("AES/GCM/NoPadding", p11);
        gcmEnc.init(Cipher.ENCRYPT_MODE, aes128, new GCMParameterSpec(128, nonce));
        gcmEnc.updateAAD(aad);
        byte[] gcmCt = gcmEnc.doFinal(plain);

        Cipher sunGcm = Cipher.getInstance("AES/GCM/NoPadding", "SunJCE");
        sunGcm.init(Cipher.DECRYPT_MODE, aes128, new GCMParameterSpec(128, nonce));
        sunGcm.updateAAD(aad);
        check(Arrays.equals(plain, sunGcm.doFinal(gcmCt)), "AES/GCM SunJCE cross-decrypt mismatch");

        // DirectByteBuffer round-trip (exercises vm.native_memory() DirectByteBuffer address bridge)
        byte[] nonce2 = new byte[12];
        for (int i = 0; i < nonce2.length; i++) {
            nonce2[i] = (byte) (0x50 + i);
        }
        ByteBuffer directIn = ByteBuffer.allocateDirect(plain.length);
        directIn.put(plain);
        directIn.flip();
        ByteBuffer directCt = ByteBuffer.allocateDirect(plain.length + 32);

        gcmEnc.init(Cipher.ENCRYPT_MODE, aes128, new GCMParameterSpec(128, nonce2));
        gcmEnc.updateAAD(aad);
        int writtenCt = gcmEnc.doFinal(directIn, directCt);
        check(writtenCt == plain.length + 16, "DirectByteBuffer GCM ciphertext length mismatch");
        directCt.flip();

        ByteBuffer directOut = ByteBuffer.allocateDirect(plain.length + 16);
        Cipher gcmDec = Cipher.getInstance("AES/GCM/NoPadding", p11);
        gcmDec.init(Cipher.DECRYPT_MODE, aes128, new GCMParameterSpec(128, nonce2));
        gcmDec.updateAAD(aad);
        int writtenPt = gcmDec.doFinal(directCt, directOut);
        directOut.flip();
        byte[] directPlain = new byte[writtenPt];
        directOut.get(directPlain);
        check(Arrays.equals(plain, directPlain), "DirectByteBuffer AES/GCM round-trip mismatch");

        // Tampered tag must throw AEADBadTagException
        byte[] tampered = gcmCt.clone();
        tampered[tampered.length - 1] ^= 0x01;
        gcmDec.init(Cipher.DECRYPT_MODE, aes128, new GCMParameterSpec(128, nonce));
        gcmDec.updateAAD(aad);
        boolean rejected = false;
        try {
            gcmDec.doFinal(tampered);
        } catch (AEADBadTagException expected) {
            rejected = true;
        }
        check(rejected, "AES/GCM tampered tag must throw AEADBadTagException");

        // 6. RSA-2048 KeyPairGenerator + SHA256withRSA sign/verify + SunRsaSign cross-verify
        KeyPairGenerator rsaGen = KeyPairGenerator.getInstance("RSA", p11);
        rsaGen.initialize(2048);
        KeyPair rsaKp = rsaGen.generateKeyPair();

        Signature rsaSig = Signature.getInstance("SHA256withRSA", p11);
        rsaSig.initSign(rsaKp.getPrivate());
        rsaSig.update(msg);
        byte[] rsaSigBytes = rsaSig.sign();

        rsaSig.initVerify(rsaKp.getPublic());
        rsaSig.update(msg);
        check(rsaSig.verify(rsaSigBytes), "PKCS11 RSA verify failed");

        Signature sunRsa = Signature.getInstance("SHA256withRSA", "SunRsaSign");
        sunRsa.initVerify(rsaKp.getPublic());
        sunRsa.update(msg);
        check(sunRsa.verify(rsaSigBytes), "SunRsaSign cross-verify failed");

        byte[] badMsg = msg.clone();
        badMsg[0] ^= 0xFF;
        rsaSig.initVerify(rsaKp.getPublic());
        rsaSig.update(badMsg);
        check(!rsaSig.verify(rsaSigBytes), "RSA verify must reject tampered data");

        // 7. EC P-256 KeyPairGenerator + SHA256withECDSA sign/verify + SunEC cross-verify
        KeyPairGenerator ecGen = KeyPairGenerator.getInstance("EC", p11);
        ecGen.initialize(new ECGenParameterSpec("secp256r1"));
        KeyPair ecKp = ecGen.generateKeyPair();

        Signature ecSig = Signature.getInstance("SHA256withECDSA", p11);
        ecSig.initSign(ecKp.getPrivate());
        ecSig.update(msg);
        byte[] ecSigBytes = ecSig.sign();

        ecSig.initVerify(ecKp.getPublic());
        ecSig.update(msg);
        check(ecSig.verify(ecSigBytes), "PKCS11 ECDSA verify failed");

        if (major == 17) {
            Signature sunEc = Signature.getInstance("SHA256withECDSA", "SunEC");
            sunEc.initVerify(ecKp.getPublic());
            sunEc.update(msg);
            check(sunEc.verify(ecSigBytes), "SunEC cross-verify failed");
        }

        ecSig.initVerify(ecKp.getPublic());
        ecSig.update(badMsg);
        check(!ecSig.verify(ecSigBytes), "ECDSA verify must reject tampered data");

        // 8. PKCS11 KeyStore login (wrong PIN rejected, right PIN works), store/read/delete SecretKey
        KeyStore ksBad = KeyStore.getInstance("PKCS11", p11);
        boolean badPinRejected = false;
        try {
            ksBad.load(null, "wrong-pin".toCharArray());
        } catch (IOException expected) {
            badPinRejected = true;
        }
        check(badPinRejected, "Wrong PIN must be rejected");

        KeyStore ks = KeyStore.getInstance("PKCS11", p11);
        ks.load(null, "1234".toCharArray());
        byte[] storeKeyBytes = new byte[16];
        for (int i = 0; i < storeKeyBytes.length; i++) {
            storeKeyBytes[i] = (byte) (0xC0 + i);
        }
        SecretKey freshAes = new SecretKeySpec(storeKeyBytes, "AES");
        ks.setEntry(
            "test-aes-key",
            new KeyStore.SecretKeyEntry(freshAes),
            new KeyStore.PasswordProtection(null)
        );
        check(ks.containsAlias("test-aes-key"), "Stored alias missing from PKCS11 KeyStore");
        Key restored = ks.getKey("test-aes-key", null);
        check(restored != null, "Restored PKCS11 secret key was null");
        ks.deleteEntry("test-aes-key");
        check(!ks.containsAlias("test-aes-key"), "Deleted alias still present in PKCS11 KeyStore");

        // Also store a native P11Key generated by KeyGenerator (exercises C_CopyObject)
        ks.setEntry(
            "test-p11-aes256",
            new KeyStore.SecretKeyEntry(aes256),
            new KeyStore.PasswordProtection(null)
        );
        check(ks.containsAlias("test-p11-aes256"), "Copied P11Key alias missing");
        ks.deleteEntry("test-p11-aes256");
        check(!ks.containsAlias("test-p11-aes256"), "Deleted P11Key alias still present");

        // 9. Optional custom functionList entry point verification
        if (customFnLibPath != null) {
            String customCfg = "--name = MockP11Custom\nlibrary = " + customFnLibPath
                + "\nslot = 0\nfunctionList = C_CustomGetFunctionList\n";
            Provider customP11 = base.configure(customCfg);
            MessageDigest customSha = MessageDigest.getInstance("SHA-256", customP11);
            check(
                Arrays.equals(expectedDigest, customSha.digest(msg)),
                "Custom functionList SHA-256 mismatch"
            );
        }

        System.out.println("PKCS11_OK_" + major);
    }
}
"#;

async fn run_pkcs11_end_to_end(
    java_version: &str,
    test_tag: &str,
    test_custom_fn: bool,
) -> Result<()> {
    let mocks = compiled_mocks()?;
    let work_dir = TempDir::new()?;
    let lib_copy = isolated_lib_copy(
        &mocks.pkcs11_lib,
        work_dir.path(),
        &format!("mock_p11_{test_tag}"),
    )?;
    let lib_str = lib_copy.to_string_lossy().replace('\\', "/");

    let custom_copy = if test_custom_fn {
        Some(isolated_lib_copy(
            &mocks.pkcs11_lib,
            work_dir.path(),
            &format!("mock_p11_custom_{test_tag}"),
        )?)
    } else {
        None
    };
    let custom_str = custom_copy
        .as_ref()
        .map(|p| p.to_string_lossy().replace('\\', "/"));

    compile_java_program(
        java_version,
        work_dir.path(),
        "Pkcs11EndToEndTest",
        PKCS11_JAVA_TEST,
        &[],
    )
    .await?;

    let mut args = vec![lib_str.as_str()];
    if let Some(c) = &custom_str {
        args.push(c.as_str());
    }
    let (stdout, _stderr) = run_java_program(
        java_version,
        work_dir.path(),
        "Pkcs11EndToEndTest",
        &args,
        &[],
        &[],
        &[],
    )
    .await?;
    assert!(
        stdout.trim().starts_with("PKCS11_OK_"),
        "unexpected stdout for Java {java_version}: {stdout}"
    );
    Ok(())
}

#[tokio::test]
async fn test_pkcs11_end_to_end_java11() -> Result<()> {
    run_pkcs11_end_to_end(JAVA_11_VERSION, "j11", false).await
}

#[tokio::test]
async fn test_pkcs11_end_to_end_java17() -> Result<()> {
    run_pkcs11_end_to_end(JAVA_17_VERSION, "j17", false).await
}

#[tokio::test]
async fn test_pkcs11_end_to_end_java21() -> Result<()> {
    run_pkcs11_end_to_end(JAVA_21_VERSION, "j21", false).await
}

#[tokio::test]
async fn test_pkcs11_end_to_end_java25() -> Result<()> {
    run_pkcs11_end_to_end(JAVA_25_VERSION, "j25", true).await
}

const NSS_SECMOD_JAVA_TEST: &str = r#"
import java.lang.reflect.Method;
import java.util.List;

public class NssSecmodEndToEndTest {
    private static void check(boolean cond, String msg) {
        if (!cond) {
            throw new AssertionError("Check failed: " + msg);
        }
    }

    public static void main(String[] args) throws Exception {
        try {
            runAll(args);
        } catch (Throwable t) {
            t.printStackTrace(System.err);
            throw t;
        }
    }

    private static void runAll(String[] args) throws Exception {
        String nssLibPath = args[0];
        String libDir = args[1];

        Class<?> secmodClass = Class.forName("sun.security.pkcs11.Secmod");
        Class<?> moduleClass = Class.forName("sun.security.pkcs11.Secmod$Module");

        Method getHandle = secmodClass.getDeclaredMethod("nssGetLibraryHandle", String.class);
        Method loadLib = secmodClass.getDeclaredMethod("nssLoadLibrary", String.class);
        Method versionCheck = secmodClass.getDeclaredMethod("nssVersionCheck", long.class, String.class);
        Method initialize = secmodClass.getDeclaredMethod(
            "nssInitialize", String.class, long.class, String.class, boolean.class
        );
        Method getModuleList = secmodClass.getDeclaredMethod("nssGetModuleList", long.class, String.class);
        java.lang.reflect.Field commonNameField = moduleClass.getDeclaredField("commonName");

        getHandle.setAccessible(true);
        loadLib.setAccessible(true);
        versionCheck.setAccessible(true);
        initialize.setAccessible(true);
        getModuleList.setAccessible(true);
        commonNameField.setAccessible(true);

        long before = (Long) getHandle.invoke(null, nssLibPath);
        check(before == 0L, "Expected 0 handle before nssLoadLibrary, got " + before);

        long handle = (Long) loadLib.invoke(null, nssLibPath);
        check(handle != 0L, "Expected non-zero handle from nssLoadLibrary");

        long after = (Long) getHandle.invoke(null, nssLibPath);
        check(after != 0L, "Expected non-zero handle from nssGetLibraryHandle after load");

        check((Boolean) versionCheck.invoke(null, handle, "3.7"), "NSS_VersionCheck(3.7) should succeed");
        check(!(Boolean) versionCheck.invoke(null, handle, "99.0"), "NSS_VersionCheck(99.0) should fail");

        check(
            (Boolean) initialize.invoke(null, "NSS_NoDB_Init", handle, null, false),
            "NSS_NoDB_Init should succeed"
        );
        check(
            (Boolean) initialize.invoke(null, "NSS_Init", handle, "sql:/tmp/mockdb", false),
            "NSS_Init with sql: prefix should pass pkcs11.txt and succeed"
        );
        check(
            (Boolean) initialize.invoke(null, "NSS_InitReadWrite", handle, "/tmp/mockdb", true),
            "NSS_InitReadWrite with legacy db should pass secmod.db and succeed"
        );

        List<?> modules = (List<?>) getModuleList.invoke(null, handle, libDir);
        check(modules != null, "Module list must not be null");
        // Internal module has slots 1, 2, 4 -> JDK-8265462 filters slot 4, leaving 2 internal + 1 external = 3.
        check(modules.size() == 3, "Expected 3 modules after JDK-8265462 slot-4 filter, got " + modules.size());

        boolean sawExternal = false;
        for (Object m : modules) {
            if ("Mock External PKCS #11 Module".equals(commonNameField.get(m))) {
                sawExternal = true;
            }
        }
        check(sawExternal, "Expected external module in nssGetModuleList");
        System.out.println("NSS_SECMOD_OK");
    }
}
"#;

async fn run_nss_secmod_end_to_end(java_version: &str, tag: &str) -> Result<()> {
    let mocks = compiled_mocks()?;
    let work_dir = TempDir::new()?;
    let nss_copy = isolated_lib_copy(&mocks.nss_lib, work_dir.path(), &format!("mock_nss_{tag}"))?;
    let nss_str = nss_copy.to_string_lossy().into_owned();
    let lib_dir_str = work_dir.path().to_string_lossy().into_owned();

    compile_java_program(
        java_version,
        work_dir.path(),
        "NssSecmodEndToEndTest",
        NSS_SECMOD_JAVA_TEST,
        &[],
    )
    .await?;

    let (stdout, _stderr) = run_java_program(
        java_version,
        work_dir.path(),
        "NssSecmodEndToEndTest",
        &[nss_str.as_str(), lib_dir_str.as_str()],
        &[],
        &[("jdk.crypto.cryptoki", "sun.security.pkcs11", "ALL-UNNAMED")],
        &[("jdk.crypto.cryptoki", "sun.security.pkcs11", "ALL-UNNAMED")],
    )
    .await?;
    if stdout.trim() != "NSS_SECMOD_OK" {
        return Err(InternalError(format!(
            "expected NSS_SECMOD_OK for Java {java_version}, got: {}",
            stdout.trim()
        )));
    }
    Ok(())
}

#[tokio::test]
async fn test_nss_secmod_end_to_end_java11() -> Result<()> {
    run_nss_secmod_end_to_end(JAVA_11_VERSION, "j11").await
}

#[tokio::test]
async fn test_nss_secmod_end_to_end_java17() -> Result<()> {
    run_nss_secmod_end_to_end(JAVA_17_VERSION, "j17").await
}

#[tokio::test]
async fn test_nss_secmod_end_to_end_java21() -> Result<()> {
    run_nss_secmod_end_to_end(JAVA_21_VERSION, "j21").await
}

#[tokio::test]
async fn test_nss_secmod_end_to_end_java25() -> Result<()> {
    run_nss_secmod_end_to_end(JAVA_25_VERSION, "j25").await
}

const LIVE_OS_PROVIDERS_JAVA_TEST: &str = r#"
import java.security.KeyStore;
import java.util.Collections;
import java.util.Locale;
import javax.security.auth.Subject;
import javax.smartcardio.CardException;
import javax.smartcardio.TerminalFactory;
import org.ietf.jgss.GSSManager;
import org.ietf.jgss.GSSName;
import org.ietf.jgss.Oid;

public class LiveOsSecurityTest {
    private static void check(boolean cond, String msg) {
        if (!cond) {
            throw new AssertionError("Check failed: " + msg);
        }
    }

    public static void main(String[] args) throws Exception {
        try {
            runAll();
        } catch (Throwable t) {
            t.printStackTrace(System.err);
            throw t;
        }
    }

    private static void runAll() throws Exception {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        String specVer = System.getProperty("java.specification.version", "8");
        int major = specVer.startsWith("1.")
            ? Integer.parseInt(specVer.substring(2).split("\\.")[0])
            : Integer.parseInt(specVer.split("\\.")[0]);

        // 1. JAAS OS Authentication (loaded reflectively because JDK 8 only ships the current OS module)
        if (os.contains("win")) {
            Class<?> ntClass = Class.forName("com.sun.security.auth.module.NTSystem");
            Object nt = ntClass.getDeclaredConstructor().newInstance();
            String name = (String) ntClass.getMethod("getName").invoke(nt);
            String sid = (String) ntClass.getMethod("getUserSID").invoke(nt);
            long token = (Long) ntClass.getMethod("getImpersonationToken").invoke(nt);
            check(name != null && !name.isEmpty(), "NTSystem name empty");
            check(sid != null && sid.startsWith("S-1-"), "NTSystem user SID invalid");
            check(token != 0L, "NTSystem impersonation token was 0");
        } else {
            Class<?> unixClass = Class.forName("com.sun.security.auth.module.UnixSystem");
            Object unix = unixClass.getDeclaredConstructor().newInstance();
            String username = (String) unixClass.getMethod("getUsername").invoke(unix);
            long uid = (Long) unixClass.getMethod("getUid").invoke(unix);
            long gid = (Long) unixClass.getMethod("getGid").invoke(unix);
            long[] groups = (long[]) unixClass.getMethod("getGroups").invoke(unix);
            check(username != null && !username.isEmpty(), "UnixSystem username empty");
            check(uid >= 0L && gid >= 0L, "UnixSystem uid/gid negative");
            check(groups != null && groups.length > 0, "UnixSystem groups empty");

            Subject subject = new Subject();
            Class<?> modClass = Class.forName("com.sun.security.auth.module.UnixLoginModule");
            javax.security.auth.spi.LoginModule mod =
                (javax.security.auth.spi.LoginModule) modClass.getDeclaredConstructor().newInstance();
            mod.initialize(subject, null, Collections.emptyMap(), Collections.emptyMap());
            check(mod.login(), "UnixLoginModule.login failed");
            check(mod.commit(), "UnixLoginModule.commit failed");
            check(!subject.getPrincipals().isEmpty(), "UnixLoginModule committed no principals");
        }

        // 2. OS Keystore (read-only; SunMSCAPI intrinsics target modular JDK 11+)
        if (os.contains("mac")) {
            KeyStore ks = KeyStore.getInstance("KeychainStore");
            ks.load(null, null);
            check(ks.size() >= 0, "KeychainStore size negative");
        } else if (os.contains("win") && major >= 11) {
            KeyStore rootKs = KeyStore.getInstance("Windows-ROOT");
            rootKs.load(null, null);
            check(rootKs.size() > 0, "Windows-ROOT should contain system roots");
            KeyStore myKs = KeyStore.getInstance("Windows-MY");
            myKs.load(null, null);
            check(myKs.size() >= 0, "Windows-MY size negative");
        }

        // 3. SmartCardIO TerminalFactory (gracefully accepts no readers / no service)
        TerminalFactory tf = TerminalFactory.getDefault();
        check(tf != null, "TerminalFactory.getDefault returned null");
        try {
            tf.terminals().list();
        } catch (CardException ignored) {
            // Expected when no physical card readers or pcscd daemon are active.
        }

        // 4. Native GSS-API provider (-Dsun.security.jgss.native=true)
        GSSManager mgr = GSSManager.getInstance();
        Oid[] mechs = mgr.getMechs();
        if (os.contains("mac")) {
            check(mechs != null && mechs.length > 0, "Native GSSManager reported no mechanisms on macOS");
            Oid krb5 = new Oid("1.2.840.113554.1.2.2");
            GSSName name = mgr.createName("alice@EXAMPLE.COM", GSSName.NT_USER_NAME);
            GSSName mn = name.canonicalize(krb5);
            byte[] exported = mn.export();
            check(
                exported != null && exported.length >= 4 && exported[0] == 0x04 && exported[1] == 0x01,
                "Expected RFC 2743 exported name token header"
            );
        }

        System.out.println("LIVE_OS_SECURITY_OK");
    }
}
"#;

async fn run_live_os_security_providers(java_version: &str) -> Result<()> {
    let work_dir = TempDir::new()?;
    compile_java_program(
        java_version,
        work_dir.path(),
        "LiveOsSecurityTest",
        LIVE_OS_PROVIDERS_JAVA_TEST,
        &[],
    )
    .await?;

    let (stdout, _stderr) = run_java_program(
        java_version,
        work_dir.path(),
        "LiveOsSecurityTest",
        &[],
        &[("sun.security.jgss.native", "true".to_string())],
        &[],
        &[],
    )
    .await?;
    if stdout.trim() != "LIVE_OS_SECURITY_OK" {
        return Err(InternalError(format!(
            "expected LIVE_OS_SECURITY_OK for Java {java_version}, got: {}",
            stdout.trim()
        )));
    }
    Ok(())
}

#[tokio::test]
async fn test_live_os_security_providers_java8() -> Result<()> {
    run_live_os_security_providers(JAVA_8_VERSION).await
}

#[tokio::test]
async fn test_live_os_security_providers_java11() -> Result<()> {
    run_live_os_security_providers(JAVA_11_VERSION).await
}

#[tokio::test]
async fn test_live_os_security_providers_java17() -> Result<()> {
    run_live_os_security_providers(JAVA_17_VERSION).await
}

#[tokio::test]
async fn test_live_os_security_providers_java21() -> Result<()> {
    run_live_os_security_providers(JAVA_21_VERSION).await
}

#[tokio::test]
async fn test_live_os_security_providers_java25() -> Result<()> {
    run_live_os_security_providers(JAVA_25_VERSION).await
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires the disposable keychain from tests/fixtures/security/with-keychain.sh"]
async fn test_keychain_identity() -> Result<()> {
    let work = TempDir::new()?;
    let class = "KeychainIdentity";
    let cert = std::env::var("RISTRETTO_TEST_KEYCHAIN_CERT")
        .map_err(|error| InternalError(error.to_string()))?;
    let pkcs12 = std::env::var("RISTRETTO_TEST_KEYCHAIN_PKCS12")
        .map_err(|error| InternalError(error.to_string()))?;
    compile_java_program(
        JAVA_25_VERSION,
        work.path(),
        class,
        include_str!("fixtures/security/KeychainIdentity.java"),
        &[],
    )
    .await?;
    compare_provider_with_openjdk(
        work.path(),
        class,
        &[("fixture.cert", cert), ("fixture.pkcs12", pkcs12)],
        &[],
        &[],
        "KEYCHAIN_IDENTITY_OK",
    )
    .await
}

#[tokio::test]
#[ignore = "requires an NSS softoken library from RISTRETTO_TEST_SOFTOKEN"]
async fn test_nss_message_recovery() -> Result<()> {
    let work = TempDir::new()?;
    let library = std::env::var("RISTRETTO_TEST_SOFTOKEN")
        .map_err(|error| InternalError(error.to_string()))?;
    let class = "NssRecovery";
    compile_java_program(
        JAVA_25_VERSION,
        work.path(),
        class,
        include_str!("fixtures/security/NssRecovery.java"),
        &[
            "--add-modules",
            "jdk.crypto.cryptoki",
            "--add-exports",
            "jdk.crypto.cryptoki/sun.security.pkcs11.wrapper=ALL-UNNAMED",
        ],
    )
    .await?;
    compare_provider_with_openjdk(
        work.path(),
        class,
        &[("fixture.softoken", library)],
        &[(
            "jdk.crypto.cryptoki",
            "sun.security.pkcs11.wrapper",
            "ALL-UNNAMED",
        )],
        &[],
        "NSS message recovery passed",
    )
    .await
}

#[tokio::test]
#[ignore = "requires the isolated realm created by tests/fixtures/security/with-kerberos-realm.sh"]
async fn test_authenticated_kerberos_exchange() -> Result<()> {
    let work_dir = TempDir::new()?;
    let class = "KerberosExchange";
    compile_java_program(
        JAVA_25_VERSION,
        work_dir.path(),
        class,
        include_str!("fixtures/security/KerberosExchange.java"),
        &[],
    )
    .await?;
    let mut properties = vec![
        ("sun.security.jgss.native", "true".to_string()),
        (
            "javax.security.auth.useSubjectCredsOnly",
            "false".to_string(),
        ),
    ];
    if let Ok(library) = std::env::var("RISTRETTO_TEST_GSS_LIBRARY") {
        properties.push(("sun.security.jgss.lib", library));
    }
    compare_provider_with_openjdk(
        work_dir.path(),
        class,
        &properties,
        &[],
        &[
            ("java.security.jgss", "sun.security.jgss", "ALL-UNNAMED"),
            ("java.security.jgss", "sun.security.krb5", "ALL-UNNAMED"),
            (
                "java.security.jgss",
                "sun.security.jgss.wrapper",
                "ALL-UNNAMED",
            ),
        ],
        "Kerberos exchange passed",
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn test_virtual_pcsc_reader_and_card() -> Result<()> {
    let work = TempDir::new()?;
    let library = work.path().join(shared_lib_name("mock_pcsc"));
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/security/mock_pcsc.rs");
    compile_cdylib(&fixture, &library).map_err(InternalError)?;
    let class = "VirtualSmartCard";
    compile_java_program(
        JAVA_25_VERSION,
        work.path(),
        class,
        include_str!("fixtures/security/VirtualSmartCard.java"),
        &[],
    )
    .await?;
    compare_provider_with_openjdk(
        work.path(),
        class,
        &[(
            "sun.security.smartcardio.library",
            library.to_string_lossy().into_owned(),
        )],
        &[],
        &[],
        "virtual smart card passed",
    )
    .await
}

#[tokio::test]
async fn test_pkcs11_native_key_round_trips() -> Result<()> {
    let work = TempDir::new()?;
    let library = isolated_lib_copy(&compiled_mocks()?.pkcs11_lib, work.path(), "token_keys")?;
    let class = "TokenKeys";
    compile_java_program(
        JAVA_25_VERSION,
        work.path(),
        class,
        include_str!("fixtures/security/TokenKeys.java"),
        &[
            "--add-modules",
            "jdk.crypto.cryptoki",
            "--add-exports",
            "jdk.crypto.cryptoki/sun.security.pkcs11.wrapper=ALL-UNNAMED",
        ],
    )
    .await?;
    compare_provider_with_openjdk(
        work.path(),
        class,
        &[("test.token", library.to_string_lossy().into_owned())],
        &[(
            "jdk.crypto.cryptoki",
            "sun.security.pkcs11.wrapper",
            "ALL-UNNAMED",
        )],
        &[],
        "token key round trips passed",
    )
    .await
}

#[cfg(target_os = "windows")]
async fn run_windows_mscapi_keystores(java_version: &str) -> Result<()> {
    let work = TempDir::new()?;
    let class = "WindowsMscapiCheck";
    let source = r#"
import java.security.KeyStore;
import java.security.Provider;
import java.security.Security;

public class WindowsMscapiCheck {
    public static void main(String[] args) throws Exception {
        Provider provider = Security.getProvider("SunMSCAPI");
        if (provider == null) {
            throw new AssertionError("SunMSCAPI provider missing");
        }
        KeyStore my = KeyStore.getInstance("Windows-MY");
        my.load(null, null);
        if (my.size() < 0) {
            throw new AssertionError("invalid Windows-MY size");
        }
        KeyStore root = KeyStore.getInstance("Windows-ROOT");
        root.load(null, null);
        if (root.size() <= 0) {
            throw new AssertionError("expected root CAs in Windows-ROOT");
        }
        System.out.println("windows mscapi passed");
    }
}
"#;
    compile_java_program(java_version, work.path(), class, source, &[]).await?;
    compare_provider_with_openjdk_version(
        java_version,
        work.path(),
        class,
        &[],
        &[],
        &[],
        "windows mscapi passed",
    )
    .await
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_windows_mscapi_keystores_java11() -> Result<()> {
    run_windows_mscapi_keystores(JAVA_11_VERSION).await
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_windows_mscapi_keystores_java17() -> Result<()> {
    run_windows_mscapi_keystores(JAVA_17_VERSION).await
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_windows_mscapi_keystores_java21() -> Result<()> {
    run_windows_mscapi_keystores(JAVA_21_VERSION).await
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_windows_mscapi_keystores_java25() -> Result<()> {
    run_windows_mscapi_keystores(JAVA_25_VERSION).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires an initialized SoftHSM token from tests/fixtures/security/with-softhsm.sh"]
async fn test_external_pkcs11_token() -> Result<()> {
    let work = tempfile::tempdir()?;
    let library = std::env::var("RISTRETTO_TEST_PKCS11_LIBRARY")
        .map_err(|error| InternalError(error.to_string()))?;
    let config = work.path().join("token.cfg");
    std::fs::write(
        &config,
        format!(
            "name = RistrettoTest\nlibrary = {library}\nslotListIndex = 0\nattributes = compatibility\n"
        ),
    )?;
    let class = "TokenOperations";
    compile_java_program(
        JAVA_25_VERSION,
        work.path(),
        class,
        include_str!("fixtures/security/TokenOperations.java"),
        &[
            "--add-modules",
            "jdk.crypto.cryptoki",
            "--add-exports",
            "jdk.crypto.cryptoki/sun.security.pkcs11.wrapper=ALL-UNNAMED",
        ],
    )
    .await?;
    compare_provider_with_openjdk(
        work.path(),
        class,
        &[
            ("test.token.config", config.to_string_lossy().into_owned()),
            ("test.token", library),
        ],
        &[(
            "jdk.crypto.cryptoki",
            "sun.security.pkcs11.wrapper",
            "ALL-UNNAMED",
        )],
        &[],
        "external token operations passed",
    )
    .await
}

async fn compare_provider_with_openjdk(
    work_dir: &Path,
    class: &str,
    properties: &[(&str, String)],
    exports: &[(&str, &str, &str)],
    opens: &[(&str, &str, &str)],
    expected: &str,
) -> Result<()> {
    compare_provider_with_openjdk_version(
        JAVA_25_VERSION,
        work_dir,
        class,
        properties,
        exports,
        opens,
        expected,
    )
    .await
}

async fn compare_provider_with_openjdk_version(
    java_version: &str,
    work_dir: &Path,
    class: &str,
    properties: &[(&str, String)],
    exports: &[(&str, &str, &str)],
    opens: &[(&str, &str, &str)],
    expected: &str,
) -> Result<()> {
    let (jdk, _, _) = runtime::version_class_loader(java_version).await?;
    let mut java = Command::new(
        jdk.join("bin")
            .join(format!("java{}", std::env::consts::EXE_SUFFIX)),
    );
    for (key, value) in properties {
        java.arg(format!("-D{key}={value}"));
    }
    for (module, package, target) in exports {
        java.arg("--add-exports")
            .arg(format!("{module}/{package}={target}"));
    }
    for (module, package, target) in opens {
        java.arg("--add-opens")
            .arg(format!("{module}/{package}={target}"));
    }
    let reference = java.arg("-cp").arg(work_dir).arg(class).output()?;
    if !reference.status.success() {
        return Err(InternalError(format!(
            "OpenJDK {java_version} {class} failed: {}",
            String::from_utf8_lossy(&reference.stderr)
        )));
    }
    let reference = String::from_utf8_lossy(&reference.stdout);
    let (actual, _) = run_java_program(
        java_version,
        work_dir,
        class,
        &[],
        properties,
        opens,
        exports,
    )
    .await?;
    if reference.trim() != expected || actual.trim() != reference.trim() {
        return Err(InternalError(format!(
            "{class} (Java {java_version}) output differed: expected {expected:?}, OpenJDK {reference:?}, Ristretto {actual:?}"
        )));
    }
    Ok(())
}
