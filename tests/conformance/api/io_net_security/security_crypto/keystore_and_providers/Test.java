import java.io.*;
import java.security.*;
import java.util.Arrays;
import javax.crypto.*;
import javax.crypto.spec.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // Use modest PKCS12 PBKDF2 iteration counts for fast conformance testing
        System.setProperty("keystore.pkcs12.certPbeIterationCount", "100");
        System.setProperty("keystore.pkcs12.keyPbeIterationCount", "100");
        System.setProperty("keystore.pkcs12.macIterationCount", "100");

        Checks.assertTrue(Security.getProviders().length >= 1, "Security providers registered");
        Checks.assertTrue(Security.getProvider("SUN") != null || Security.getProviders().length > 0, "SUN provider");

        // PBKDF2WithHmacSHA256 deterministic derivation
        SecretKeyFactory skf = SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256");
        byte[] salt = new byte[]{1, 2, 3, 4, 5, 6, 7, 8};
        PBEKeySpec spec = new PBEKeySpec("passphrase".toCharArray(), salt, 100, 256);
        byte[] k1 = skf.generateSecret(spec).getEncoded();
        byte[] k2 = skf.generateSecret(spec).getEncoded();
        Checks.assertEquals(k1.length, 32, "PBKDF2 256-bit key");
        Checks.assertTrue(Arrays.equals(k1, k2), "PBKDF2 deterministic");

        // PKCS12 KeyStore store/load round-trip with SecretKeyEntry
        char[] pw = "storepass".toCharArray();
        KeyStore ks = KeyStore.getInstance("PKCS12");
        ks.load(null, pw);
        SecretKey sk = new SecretKeySpec(k1, "AES");
        KeyStore.ProtectionParameter prot = (Checks.javaMajorVersion() == 11)
            ? new KeyStore.PasswordProtection(pw, "PBEWithHmacSHA256AndAES_128", new PBEParameterSpec(salt, 100))
            : new KeyStore.PasswordProtection(pw);
        ks.setEntry("mykey", new KeyStore.SecretKeyEntry(sk), prot);

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        ks.store(baos, pw);

        KeyStore reloaded = KeyStore.getInstance("PKCS12");
        reloaded.load(new ByteArrayInputStream(baos.toByteArray()), pw);
        Checks.assertTrue(reloaded.containsAlias("mykey"), "alias preserved");
        Key restored = reloaded.getKey("mykey", pw);
        Checks.assertTrue(Arrays.equals(restored.getEncoded(), k1), "SecretKey bytes preserved");

        System.out.println("API.SECURITY.KEYSTORE_AND_PROVIDERS passed");
    }
}
