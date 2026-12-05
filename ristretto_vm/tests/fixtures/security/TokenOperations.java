import java.nio.ByteBuffer;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.KeyStore;
import java.security.MessageDigest;
import java.security.Provider;
import java.security.Security;
import java.security.Signature;
import java.security.spec.ECGenParameterSpec;
import java.security.spec.MGF1ParameterSpec;
import java.security.spec.PSSParameterSpec;
import java.util.Arrays;
import java.util.HexFormat;
import javax.crypto.Cipher;
import javax.crypto.KeyAgreement;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.IvParameterSpec;
import javax.crypto.spec.SecretKeySpec;
import sun.security.pkcs11.wrapper.CK_ATTRIBUTE;
import sun.security.pkcs11.wrapper.CK_GCM_PARAMS;
import sun.security.pkcs11.wrapper.CK_MECHANISM;
import sun.security.pkcs11.wrapper.PKCS11;
import static sun.security.pkcs11.wrapper.PKCS11Constants.*;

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
        Cipher software = Cipher.getInstance("AES/GCM/NoPadding", "SunJCE");
        software.init(Cipher.ENCRYPT_MODE, key, parameters);
        byte[] ciphertext = software.doFinal(message);
        Cipher hardware = Cipher.getInstance("AES/GCM/NoPadding", token);
        hardware.init(Cipher.DECRYPT_MODE, key, parameters);
        ByteBuffer plaintext = ByteBuffer.allocateDirect(hardware.getOutputSize(ciphertext.length) + 11);
        plaintext.position(11);
        check(hardware.doFinal(direct(ciphertext), plaintext) == message.length, "GCM output length");
        plaintext.flip();
        plaintext.position(11);
        byte[] result = new byte[plaintext.remaining()];
        plaintext.get(result);
        check(Arrays.equals(message, result), "authenticated GCM plaintext");

        checkAuthenticatedData(message, key);
    }

    static void checkAuthenticatedData(byte[] message, SecretKeySpec key) throws Exception {
        // Give the token the AAD on its first initialization. SunPKCS11 otherwise
        // starts GCM twice, and SoftHSM 2.7 keeps the first operation active.
        byte[] aad = { 3, 1, 4 };
        byte[] iv = new byte[12];
        iv[0] = 1;
        Cipher reference = Cipher.getInstance("AES/GCM/NoPadding", "SunJCE");
        reference.init(Cipher.ENCRYPT_MODE, key, new GCMParameterSpec(128, iv));
        reference.updateAAD(aad);
        byte[] ciphertext = reference.doFinal(message);

        PKCS11 pkcs11 = PKCS11.getInstance(System.getProperty("test.token"), "C_GetFunctionList", null, false);
        long session = pkcs11.C_OpenSession(pkcs11.C_GetSlotList(true)[0],
                CKF_SERIAL_SESSION | CKF_RW_SESSION, null, null);
        try {
            CK_ATTRIBUTE[] attrs = { new CK_ATTRIBUTE(CKA_CLASS, CKO_SECRET_KEY),
                    new CK_ATTRIBUTE(CKA_KEY_TYPE, CKK_AES), new CK_ATTRIBUTE(CKA_VALUE, key.getEncoded()),
                    new CK_ATTRIBUTE(CKA_TOKEN, false), new CK_ATTRIBUTE(CKA_DECRYPT, true) };
            long handle = pkcs11.C_CreateObject(session, attrs);
            CK_MECHANISM mechanism = new CK_MECHANISM(CKM_AES_GCM, new CK_GCM_PARAMS(128, iv, aad));
            pkcs11.C_GCMDecryptInitWithRetry(session, mechanism, handle, true);
            byte[] plain = new byte[ciphertext.length];
            int count = pkcs11.C_Decrypt(session, 0, ciphertext, 0, ciphertext.length, 0, plain, 0, plain.length);
            check(count == message.length && Arrays.equals(message, Arrays.copyOf(plain, count)),
                    "token GCM decryption with AAD");
        } finally {
            pkcs11.C_CloseSession(session);
        }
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

        // Use the token's single-part ECDSA operation on the SHA-256 digest.
        byte[] hash = MessageDigest.getInstance("SHA-256", token).digest(shared);
        Signature signer = Signature.getInstance("NONEwithECDSA", token);
        signer.initSign(first.getPrivate());
        signer.update(direct(hash));
        byte[] signature = signer.sign();
        Signature verifier = Signature.getInstance("SHA256withECDSA", "SunEC");
        verifier.initVerify(first.getPublic());
        verifier.update(shared);
        check(verifier.verify(signature), "token signature verified by SunEC");
    }

    static void checkCtrCounter(Provider token) throws Exception {
        // NIST SP 800-38A F.5.1, first two blocks of the AES-128 CTR example.
        HexFormat hex = HexFormat.of();
        SecretKeySpec key = new SecretKeySpec(hex.parseHex("2b7e151628aed2a6abf7158809cf4f3c"), "AES");
        IvParameterSpec counter = new IvParameterSpec(hex.parseHex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff"));
        byte[] plain = hex.parseHex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        byte[] ciphertext = hex.parseHex("874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff");
        Cipher cipher = Cipher.getInstance("AES/CTR/NoPadding", token);
        cipher.init(Cipher.ENCRYPT_MODE, key, counter);
        check(Arrays.equals(cipher.doFinal(plain), ciphertext), "AES CTR carry across blocks");
        cipher.init(Cipher.DECRYPT_MODE, key, counter);
        check(Arrays.equals(cipher.doFinal(ciphertext, 0, 21), Arrays.copyOf(plain, 21)), "partial CTR block");
    }

    static void checkMultipartRsa(Provider token, KeyPair rsa) throws Exception {
        byte[] message = new byte[4097];
        for (int i = 0; i < message.length; i++) message[i] = (byte)(i * 31);
        Signature signer = Signature.getInstance("SHA256withRSA", token);
        signer.initSign(rsa.getPrivate());
        signer.update(message, 0, 103);
        signer.update(direct(Arrays.copyOfRange(message, 103, message.length)));
        byte[] signature = signer.sign();
        Signature reference = Signature.getInstance("SHA256withRSA", "SunRsaSign");
        reference.initVerify(rsa.getPublic());
        reference.update(message);
        check(reference.verify(signature), "software provider verifies multipart token signature");

        Signature verifier = Signature.getInstance("SHA256withRSA", token);
        verifier.initVerify(rsa.getPublic());
        verifier.update(direct(Arrays.copyOfRange(message, 0, 211)));
        verifier.update(message, 211, message.length - 211);
        check(verifier.verify(signature), "token verifies mixed direct and heap updates");
        verifier.update(message, 0, message.length - 1);
        check(!verifier.verify(signature), "token rejects truncated message");
        verifier.update(message);
        check(verifier.verify(signature), "verification restarts after mismatch");
    }

    static void checkPss(Provider token) throws Exception {
        KeyPairGenerator generator = KeyPairGenerator.getInstance("RSA", token);
        generator.initialize(2048);
        KeyPair rsa = generator.generateKeyPair();
        checkMultipartRsa(token, rsa);
        PSSParameterSpec parameters = new PSSParameterSpec("SHA-256", "MGF1", MGF1ParameterSpec.SHA256, 32, 1);
        byte[] message = {3, 1, 4, 1, 5, 9};
        Signature signer = Signature.getInstance("RSASSA-PSS", token);
        signer.setParameter(parameters);
        signer.initSign(rsa.getPrivate());
        signer.update(direct(message));
        byte[] signature = signer.sign();
        Signature verifier = Signature.getInstance("RSASSA-PSS", "SunRsaSign");
        verifier.setParameter(parameters);
        verifier.initVerify(rsa.getPublic());
        verifier.update(message);
        check(verifier.verify(signature), "RSA-PSS signature with SHA-256/MGF1 and 32-byte salt");
        verifier.update((byte) 0);
        check(!verifier.verify(signature), "RSA-PSS rejects a different message");
    }

    public static void main(String[] args) throws Exception {
        Provider token = Security.getProvider("SunPKCS11").configure(System.getProperty("test.token.config"));
        KeyStore store = KeyStore.getInstance("PKCS11", token);
        store.load(null, "123456".toCharArray());
        // A live token key keeps an authenticated session open across digest operations.
        KeyPair first = generateKeyPair(token);
        checkPss(token);
        checkDigestAndCipher(token);
        checkEc(token, first);
        checkCtrCounter(token);
        System.out.println("external token operations passed");
    }
}
