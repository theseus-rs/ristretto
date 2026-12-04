import java.nio.charset.StandardCharsets;
import java.security.*;
import java.security.spec.ECGenParameterSpec;
import java.util.Arrays;
import javax.crypto.KeyAgreement;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        byte[] msg = "sign this EC conformance payload".getBytes(StandardCharsets.UTF_8);

        // ECDSA (secp256r1) sign, verify, tamper-reject
        KeyPairGenerator ecKpg = KeyPairGenerator.getInstance("EC");
        ecKpg.initialize(new ECGenParameterSpec("secp256r1"));
        KeyPair ecA = ecKpg.generateKeyPair();
        KeyPair ecB = ecKpg.generateKeyPair();

        Signature ecdsa = Signature.getInstance("SHA256withECDSA");
        ecdsa.initSign(ecA.getPrivate());
        ecdsa.update(msg);
        byte[] sig = ecdsa.sign();

        ecdsa.initVerify(ecA.getPublic());
        ecdsa.update(msg);
        Checks.assertTrue(ecdsa.verify(sig), "ECDSA valid signature");

        ecdsa.initVerify(ecA.getPublic());
        ecdsa.update("tampered".getBytes(StandardCharsets.UTF_8));
        Checks.assertFalse(ecdsa.verify(sig), "ECDSA rejects tampered message");

        // ECDH shared secret agreement
        KeyAgreement kaA = KeyAgreement.getInstance("ECDH");
        kaA.init(ecA.getPrivate());
        kaA.doPhase(ecB.getPublic(), true);
        byte[] secretA = kaA.generateSecret();

        KeyAgreement kaB = KeyAgreement.getInstance("ECDH");
        kaB.init(ecB.getPrivate());
        kaB.doPhase(ecA.getPublic(), true);
        byte[] secretB = kaB.generateSecret();
        Checks.assertTrue(secretA.length == 32 && Arrays.equals(secretA, secretB), "ECDH shared secrets equal");

        System.out.println("API.SECURITY.EC_SIGNATURES_AND_ECDH passed");
    }
}
