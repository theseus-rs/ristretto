import java.nio.charset.StandardCharsets;
import java.security.*;
import java.util.Arrays;
import javax.crypto.*;
import javax.crypto.spec.*;
import support.Checks;

public class Test {
    static String hex(byte[] b) {
        StringBuilder sb = new StringBuilder();
        for (byte v : b) sb.append(String.format("%02x", v & 0xFF));
        return sb.toString();
    }

    public static void main(String[] args) throws Exception {
        // SHA-256 known vector for "abc"
        MessageDigest sha256 = MessageDigest.getInstance("SHA-256");
        Checks.assertEquals(
            hex(sha256.digest("abc".getBytes(StandardCharsets.US_ASCII))),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "SHA-256('abc')"
        );

        // HmacSHA256 RFC 4231 Test Case 2 (key="Jefe", data="what do ya want for nothing?")
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec("Jefe".getBytes(StandardCharsets.US_ASCII), "HmacSHA256"));
        Checks.assertEquals(
            hex(mac.doFinal("what do ya want for nothing?".getBytes(StandardCharsets.US_ASCII))),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            "HmacSHA256 RFC 4231"
        );

        // AES/CBC/PKCS5Padding
        SecretKey aesKey = new SecretKeySpec(new byte[16], "AES");
        byte[] iv16 = new byte[16];
        for (int i = 0; i < 16; i++) iv16[i] = (byte) (i + 1);
        byte[] plain = "Confidential conformance message!".getBytes(StandardCharsets.UTF_8);

        Cipher cbcEnc = Cipher.getInstance("AES/CBC/PKCS5Padding");
        cbcEnc.init(Cipher.ENCRYPT_MODE, aesKey, new IvParameterSpec(iv16));
        byte[] cbcCt = cbcEnc.doFinal(plain);

        Cipher cbcDec = Cipher.getInstance("AES/CBC/PKCS5Padding");
        cbcDec.init(Cipher.DECRYPT_MODE, aesKey, new IvParameterSpec(iv16));
        Checks.assertTrue(Arrays.equals(cbcDec.doFinal(cbcCt), plain), "AES-CBC round-trip");

        // AES/GCM/NoPadding with AAD + tamper detection
        byte[] iv12 = new byte[12];
        byte[] aad = "header-aad".getBytes(StandardCharsets.US_ASCII);
        Cipher gcmEnc = Cipher.getInstance("AES/GCM/NoPadding");
        gcmEnc.init(Cipher.ENCRYPT_MODE, aesKey, new GCMParameterSpec(128, iv12));
        gcmEnc.updateAAD(aad);
        byte[] gcmCt = gcmEnc.doFinal(plain);

        Cipher gcmDec = Cipher.getInstance("AES/GCM/NoPadding");
        gcmDec.init(Cipher.DECRYPT_MODE, aesKey, new GCMParameterSpec(128, iv12));
        gcmDec.updateAAD(aad);
        Checks.assertTrue(Arrays.equals(gcmDec.doFinal(gcmCt), plain), "AES-GCM round-trip");

        // Tamper ciphertext -> AEADBadTagException
        gcmCt[0] ^= 0x01;
        Cipher gcmBad = Cipher.getInstance("AES/GCM/NoPadding");
        gcmBad.init(Cipher.DECRYPT_MODE, aesKey, new GCMParameterSpec(128, iv12));
        gcmBad.updateAAD(aad);
        Checks.assertThrows(AEADBadTagException.class, () -> gcmBad.doFinal(gcmCt), "tampered GCM throws AEADBadTagException");

        System.out.println("API.SECURITY.DIGEST_MAC_CIPHER passed");
    }
}
