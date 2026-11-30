import java.nio.charset.StandardCharsets;
import java.security.*;
public class Test {
    public static void main(String[] args) throws Exception {
        MessageDigest sha = MessageDigest.getInstance("SHA-256");
        byte[] d = sha.digest("abc".getBytes(StandardCharsets.UTF_8));
        StringBuilder hex = new StringBuilder();
        for (byte b : d) hex.append(String.format("%02x", b & 0xFF));
        if (!"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".equals(hex.toString())) {
            throw new AssertionError("SHA-256 mismatch: " + hex);
        }
        SecureRandom sr = new SecureRandom();
        byte[] r = new byte[32];
        sr.nextBytes(r);
        int nz = 0;
        for (byte b : r) if (b != 0) nz++;
        if (nz == 0) throw new AssertionError("all-zero SecureRandom");
        System.out.println("API.STDLIB.SECURITY_DIGEST_RANDOM passed");
    }
}
