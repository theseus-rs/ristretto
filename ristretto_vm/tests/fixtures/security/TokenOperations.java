import java.nio.ByteBuffer;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.Provider;
import java.security.Security;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyAgreement;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

public class TokenOperations {
    static void check(boolean value, String message) {
        if (!value) throw new AssertionError(message);
    }

    static ByteBuffer direct(byte[] bytes) {
        ByteBuffer buffer = ByteBuffer.allocateDirect(bytes.length + 7);
        buffer.position(7);
        buffer.put(bytes);
        buffer.flip();
        buffer.position(7);
        return buffer;
    }

    static void checkDigestAndCipher(Provider token) throws Exception {
        byte[] message = new byte[241];
        for (int i = 0; i < message.length; i++) message[i] = (byte) (i * 17);
        MessageDigest digest = MessageDigest.getInstance("SHA-256", token);
        digest.update(direct(Arrays.copyOfRange(message, 0, 128)));
        digest.update(message, 128, message.length - 128);
        byte[] expected = MessageDigest.getInstance("SHA-256", "SUN").digest(message);
        check(Arrays.equals(expected, digest.digest()), "digest across direct and array storage");
        check(Arrays.equals(expected, digest.digest(message)), "digest reset and single-part input");

        SecretKeySpec key = new SecretKeySpec(new byte[16], "AES");
        GCMParameterSpec parameters = new GCMParameterSpec(128, new byte[12]);
        byte[] aad = { 3, 1, 4 };
        Cipher software = Cipher.getInstance("AES/GCM/NoPadding", "SunJCE");
        software.init(Cipher.ENCRYPT_MODE, key, parameters);
        software.updateAAD(aad);
        byte[] ciphertext = software.doFinal(message);
        Cipher hardware = Cipher.getInstance("AES/GCM/NoPadding", token);
        hardware.init(Cipher.DECRYPT_MODE, key, parameters);
        hardware.updateAAD(aad);
        ByteBuffer plaintext = ByteBuffer.allocateDirect(hardware.getOutputSize(ciphertext.length) + 11);
        plaintext.position(11);
        check(hardware.doFinal(direct(ciphertext), plaintext) == message.length, "GCM output length");
        plaintext.flip();
        plaintext.position(11);
        byte[] result = new byte[plaintext.remaining()];
        plaintext.get(result);
        check(Arrays.equals(message, result), "authenticated GCM plaintext");
    }

    static KeyPair generateKeyPair(Provider token) throws Exception {
        ECGenParameterSpec curve = new ECGenParameterSpec("secp256r1");
        KeyPairGenerator tokenGenerator = KeyPairGenerator.getInstance("EC", token);
        tokenGenerator.initialize(curve);
        return tokenGenerator.generateKeyPair();
    }

    static void checkEc(Provider token, KeyPair first) throws Exception {
        ECGenParameterSpec curve = new ECGenParameterSpec("secp256r1");
        KeyPairGenerator softwareGenerator = KeyPairGenerator.getInstance("EC", "SunEC");
        softwareGenerator.initialize(curve);
        KeyPair second = softwareGenerator.generateKeyPair();
        KeyAgreement ecdh = KeyAgreement.getInstance("ECDH", token);
        ecdh.init(first.getPrivate());
        ecdh.doPhase(second.getPublic(), true);
        byte[] shared = ecdh.generateSecret();
        KeyAgreement reference = KeyAgreement.getInstance("ECDH", "SunEC");
        reference.init(second.getPrivate());
        reference.doPhase(first.getPublic(), true);
        check(shared.length == 32 && Arrays.equals(shared, reference.generateSecret()), "ECDH key agreement");

        Signature signer = Signature.getInstance("SHA256withECDSA", token);
        signer.initSign(first.getPrivate());
        signer.update(direct(shared));
        byte[] signature = signer.sign();
        Signature verifier = Signature.getInstance("SHA256withECDSA", "SunEC");
        verifier.initVerify(first.getPublic());
        verifier.update(shared);
        check(verifier.verify(signature), "token signature verified by SunEC");
    }

    public static void main(String[] args) throws Exception {
        Provider token = Security.getProvider("SunPKCS11").configure(System.getProperty("test.token.config"));
        KeyStore store = KeyStore.getInstance("PKCS11", token);
        store.load(null, "123456".toCharArray());
        // A live token key keeps an authenticated session open across digest operations.
        KeyPair first = generateKeyPair(token);
        checkDigestAndCipher(token);
        checkEc(token, first);
        System.out.println("external token operations passed");
    }
}
