import java.nio.charset.StandardCharsets;
import java.security.*;
import java.security.spec.*;
import java.util.Random;
import support.Checks;

public class Test {
    private static SecureRandom deterministicRandom(long seed) {
        final Random rng = new Random(seed);
        return new SecureRandom() {
            @Override
            public void nextBytes(byte[] bytes) {
                rng.nextBytes(bytes);
            }
        };
    }

    public static void main(String[] args) throws Exception {
        byte[] msg = "sign this conformance payload".getBytes(StandardCharsets.UTF_8);

        // RSA 512-bit sign, verify, tamper-reject, and X509/PKCS8 KeyFactory round-trip
        KeyPairGenerator rsaKpg = KeyPairGenerator.getInstance("RSA");
        rsaKpg.initialize(512, deterministicRandom(1L));
        KeyPair rsa = rsaKpg.generateKeyPair();

        KeyFactory rsaKf = KeyFactory.getInstance("RSA");
        PublicKey rsaPub = rsaKf.generatePublic(new X509EncodedKeySpec(rsa.getPublic().getEncoded()));
        PrivateKey rsaPriv = rsaKf.generatePrivate(new PKCS8EncodedKeySpec(rsa.getPrivate().getEncoded()));

        Signature rsaSig = Signature.getInstance("SHA256withRSA");
        rsaSig.initSign(rsaPriv);
        rsaSig.update(msg);
        byte[] rsig = rsaSig.sign();

        rsaSig.initVerify(rsaPub);
        rsaSig.update(msg);
        Checks.assertTrue(rsaSig.verify(rsig), "RSA valid signature");

        rsaSig.initVerify(rsaPub);
        rsaSig.update("tampered".getBytes(StandardCharsets.UTF_8));
        Checks.assertFalse(rsaSig.verify(rsig), "RSA rejects tampered message");

        // DSA 512-bit sign, verify, and tamper-reject
        KeyPairGenerator dsaKpg = KeyPairGenerator.getInstance("DSA");
        dsaKpg.initialize(512, deterministicRandom(2L));
        KeyPair dsa = dsaKpg.generateKeyPair();

        Signature dsaSig = Signature.getInstance("SHA256withDSA");
        dsaSig.initSign(dsa.getPrivate(), deterministicRandom(3L));
        dsaSig.update(msg);
        byte[] dsig = dsaSig.sign();

        dsaSig.initVerify(dsa.getPublic());
        dsaSig.update(msg);
        Checks.assertTrue(dsaSig.verify(dsig), "DSA valid signature");

        dsaSig.initVerify(dsa.getPublic());
        dsaSig.update("tampered".getBytes(StandardCharsets.UTF_8));
        Checks.assertFalse(dsaSig.verify(dsig), "DSA rejects tampered message");

        System.out.println("API.SECURITY.ASYMMETRIC_SIGNATURES passed");
    }
}
