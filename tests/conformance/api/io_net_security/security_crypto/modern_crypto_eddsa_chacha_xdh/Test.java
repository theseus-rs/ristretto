import java.nio.charset.StandardCharsets;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.security.Signature;
import java.security.spec.MGF1ParameterSpec;
import java.security.spec.PSSParameterSpec;
import java.util.Arrays;
import java.util.Random;
import javax.crypto.Cipher;
import javax.crypto.KeyAgreement;
import javax.crypto.SecretKey;
import javax.crypto.SecretKeyFactory;
import javax.crypto.spec.IvParameterSpec;
import javax.crypto.spec.PBEKeySpec;
import javax.crypto.spec.SecretKeySpec;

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
        byte[] msg = "modern-crypto-conformance-message".getBytes(StandardCharsets.UTF_8);

        // 1. Ed25519 signature
        KeyPairGenerator edKpg = KeyPairGenerator.getInstance("Ed25519");
        KeyPair edKp = edKpg.generateKeyPair();
        Signature edSig = Signature.getInstance("Ed25519");
        edSig.initSign(edKp.getPrivate());
        edSig.update(msg);
        byte[] sigBytes = edSig.sign();
        edSig.initVerify(edKp.getPublic());
        edSig.update(msg);
        System.out.println("ED25519:" + edSig.verify(sigBytes));

        // 2. X25519 key agreement
        KeyPairGenerator xKpg = KeyPairGenerator.getInstance("X25519");
        KeyPair kpA = xKpg.generateKeyPair();
        KeyPair kpB = xKpg.generateKeyPair();
        KeyAgreement kaA = KeyAgreement.getInstance("X25519");
        kaA.init(kpA.getPrivate());
        kaA.doPhase(kpB.getPublic(), true);
        KeyAgreement kaB = KeyAgreement.getInstance("X25519");
        kaB.init(kpB.getPrivate());
        kaB.doPhase(kpA.getPublic(), true);
        byte[] secA = kaA.generateSecret();
        byte[] secB = kaB.generateSecret();
        System.out.println("X25519:" + (secA.length == 32 && Arrays.equals(secA, secB)));

        // 3. ChaCha20-Poly1305 AEAD
        SecretKey key = new SecretKeySpec(secA, "ChaCha20");
        byte[] nonce = new byte[12];
        new SecureRandom().nextBytes(nonce);
        Cipher enc = Cipher.getInstance("ChaCha20-Poly1305");
        enc.init(Cipher.ENCRYPT_MODE, key, new IvParameterSpec(nonce));
        enc.updateAAD("aad-header".getBytes(StandardCharsets.UTF_8));
        byte[] ct = enc.doFinal(msg);
        Cipher dec = Cipher.getInstance("ChaCha20-Poly1305");
        dec.init(Cipher.DECRYPT_MODE, key, new IvParameterSpec(nonce));
        dec.updateAAD("aad-header".getBytes(StandardCharsets.UTF_8));
        System.out.println("CHACHA20:" + Arrays.equals(msg, dec.doFinal(ct)));

        // 4. RSASSA-PSS
        KeyPairGenerator rsaKpg = KeyPairGenerator.getInstance("RSA");
        rsaKpg.initialize(1024, deterministicRandom(13L));
        KeyPair rsaKp = rsaKpg.generateKeyPair();
        Signature pss = Signature.getInstance("RSASSA-PSS");
        PSSParameterSpec pssSpec = new PSSParameterSpec("SHA-256", "MGF1", MGF1ParameterSpec.SHA256, 32, 1);
        pss.setParameter(pssSpec);
        pss.initSign(rsaKp.getPrivate(), deterministicRandom(2L));
        pss.update(msg);
        byte[] rsaSig = pss.sign();
        pss.initVerify(rsaKp.getPublic());
        pss.update(msg);
        System.out.println("RSAPSS:" + pss.verify(rsaSig));

        // 5. SHA3-256 and PBKDF2WithHmacSHA256
        byte[] sha3 = MessageDigest.getInstance("SHA3-256").digest(msg);
        SecretKeyFactory skf = SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256");
        byte[] derived = skf.generateSecret(new PBEKeySpec("pass".toCharArray(), nonce, 100, 256)).getEncoded();
        System.out.println("SHA3_LEN:" + sha3.length + "|PBKDF2_LEN:" + derived.length);
    }
}
