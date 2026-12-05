import java.nio.charset.StandardCharsets;
import java.security.*;
import java.security.spec.ECGenParameterSpec;
import java.util.Arrays;
import javax.crypto.KeyAgreement;
import support.Checks;

public class Test {
    private static void verifyCurve(String curve, String sigAlg, int secretBytes) throws Exception {
        byte[] msg = ("EC conformance payload for " + curve).getBytes(StandardCharsets.UTF_8);

        KeyPairGenerator kpg = KeyPairGenerator.getInstance("EC");
        kpg.initialize(new ECGenParameterSpec(curve));
        KeyPair a = kpg.generateKeyPair();
        KeyPair b = kpg.generateKeyPair();

        Signature sig = Signature.getInstance(sigAlg);
        sig.initSign(a.getPrivate());
        sig.update(msg);
        byte[] signature = sig.sign();
        Checks.assertTrue(signature != null && signature.length > 0, curve + " signature non-empty");

        sig.initVerify(a.getPublic());
        sig.update(msg);
        Checks.assertTrue(sig.verify(signature), curve + " signature verifies");

        sig.initVerify(a.getPublic());
        sig.update("tampered".getBytes(StandardCharsets.UTF_8));
        Checks.assertFalse(sig.verify(signature), curve + " rejects tampered message");

        sig.initVerify(b.getPublic());
        sig.update(msg);
        Checks.assertFalse(sig.verify(signature), curve + " rejects wrong key");

        KeyAgreement kaA = KeyAgreement.getInstance("ECDH");
        kaA.init(a.getPrivate());
        kaA.doPhase(b.getPublic(), true);
        byte[] secretA = kaA.generateSecret();

        KeyAgreement kaB = KeyAgreement.getInstance("ECDH");
        kaB.init(b.getPrivate());
        kaB.doPhase(a.getPublic(), true);
        byte[] secretB = kaB.generateSecret();

        Checks.assertEquals(secretA.length, secretBytes, curve + " ECDH secret length");
        Checks.assertTrue(Arrays.equals(secretA, secretB), curve + " ECDH secrets match");
    }

    public static void main(String[] args) throws Exception {
        verifyCurve("secp256r1", "SHA256withECDSA", 32);
        verifyCurve("secp384r1", "SHA384withECDSA", 48);
        verifyCurve("secp521r1", "SHA512withECDSA", 66);
        System.out.println("API.SECURITY.EC_CURVES_P256_P384_P521 passed");
    }
}
