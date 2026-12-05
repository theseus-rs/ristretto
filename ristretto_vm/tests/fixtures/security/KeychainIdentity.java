import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.security.PrivateKey;
import java.security.Signature;
import java.security.cert.Certificate;
import java.security.cert.CertificateFactory;

public class KeychainIdentity {
    private static void checkKeyEntryRoundTrip(KeyStore store) throws Exception {
        char[] password = "fixture-pass".toCharArray();
        KeyStore source = KeyStore.getInstance("PKCS12");
        try (InputStream in = Files.newInputStream(Path.of(System.getProperty("fixture.pkcs12")))) {
            source.load(in, password);
        }
        Certificate[] chain = source.getCertificateChain("roundtrip");
        if (store.getCertificateAlias(chain[0]) != null) {
            throw new AssertionError("pending identity already exists in the keychain");
        }
        store.setKeyEntry("ristretto-roundtrip", source.getKey("roundtrip", password), password, chain);
        store.store(null, null);
        store.load(null, null);
        String alias = store.getCertificateAlias(chain[0]);
        if (alias == null || !store.isKeyEntry(alias) || !chain[0].equals(store.getCertificate(alias))) {
            throw new AssertionError("stored identity was not found after reopening the keychain");
        }
        store.deleteEntry(alias);
        store.store(null, null);
        store.load(null, null);
        if (store.getCertificateAlias(chain[0]) != null) {
            throw new AssertionError("deleted identity still present after reopening the keychain");
        }
    }

    public static void main(String[] args) throws Exception {
        Certificate expected;
        try (InputStream in = Files.newInputStream(Path.of(System.getProperty("fixture.cert")))) {
            expected = CertificateFactory.getInstance("X.509").generateCertificate(in);
        }
        KeyStore store = KeyStore.getInstance("KeychainStore", "Apple");
        // Reload to exercise the release of native key and certificate handles.
        store.load(null, null);
        store.load(null, null);
        String alias = store.getCertificateAlias(expected);
        if (alias == null || !store.isKeyEntry(alias) || store.getCreationDate(alias) == null) {
            throw new AssertionError("missing keychain identity");
        }
        Certificate[] chain = store.getCertificateChain(alias);
        if (chain == null || chain.length != 1 || !expected.equals(chain[0])) {
            throw new AssertionError("unexpected certificate chain");
        }
        PrivateKey key = (PrivateKey) store.getKey(alias, "export-passphrase".toCharArray());
        Signature signature = Signature.getInstance("SHA256withRSA");
        byte[] message = "keychain identity".getBytes(StandardCharsets.US_ASCII);
        signature.initSign(key);
        signature.update(message);
        byte[] signed = signature.sign();
        signature.initVerify(expected);
        signature.update(message);
        if (!signature.verify(signed)) {
            throw new AssertionError("signature does not match keychain certificate");
        }
        checkKeyEntryRoundTrip(store);
        System.out.println("KEYCHAIN_IDENTITY_OK");
    }
}
