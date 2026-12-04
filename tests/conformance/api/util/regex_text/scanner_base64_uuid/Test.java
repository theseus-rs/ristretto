import java.nio.charset.StandardCharsets;
import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Scanner
        Scanner sc = new Scanner("42 3.5 hello true").useLocale(Locale.US);
        Checks.assertEquals(sc.nextInt(), 42, "nextInt");
        Checks.assertEquals(Double.doubleToRawLongBits(sc.nextDouble()), Double.doubleToRawLongBits(3.5), "nextDouble");
        Checks.assertEquals(sc.next(), "hello", "next");
        Checks.assertTrue(sc.nextBoolean(), "nextBoolean");
        Checks.assertFalse(sc.hasNext(), "exhausted");
        sc.close();

        // Base64 Basic, URL, MIME
        byte[] data = "Hello, Ristretto! ?>?".getBytes(StandardCharsets.UTF_8);
        String basic = Base64.getEncoder().encodeToString(data);
        Checks.assertTrue(Arrays.equals(Base64.getDecoder().decode(basic), data), "Base64 basic round-trip");

        String urlEnc = Base64.getUrlEncoder().withoutPadding().encodeToString(data);
        Checks.assertFalse(urlEnc.contains("+") || urlEnc.contains("/") || urlEnc.contains("="), "Base64 URL safe no padding");
        Checks.assertTrue(Arrays.equals(Base64.getUrlDecoder().decode(urlEnc), data), "Base64 URL decode");

        byte[] big = new byte[100];
        for (int i = 0; i < big.length; i++) big[i] = (byte) i;
        String mime = Base64.getMimeEncoder().encodeToString(big);
        Checks.assertTrue(mime.contains("\r\n"), "MIME line wrap");
        Checks.assertTrue(Arrays.equals(Base64.getMimeDecoder().decode(mime), big), "MIME decode");
        Checks.assertThrows(IllegalArgumentException.class, () -> Base64.getDecoder().decode("!!!invalid!!!"), "invalid Base64");

        // UUID v3 and v4
        UUID u3a = UUID.nameUUIDFromBytes("ristretto".getBytes(StandardCharsets.UTF_8));
        UUID u3b = UUID.nameUUIDFromBytes("ristretto".getBytes(StandardCharsets.UTF_8));
        Checks.assertEquals(u3a, u3b, "UUID v3 deterministic");
        Checks.assertEquals(u3a.version(), 3, "UUID version 3");
        Checks.assertEquals(UUID.fromString(u3a.toString()), u3a, "UUID.fromString round-trip");

        UUID u4 = UUID.randomUUID();
        Checks.assertEquals(u4.version(), 4, "UUID version 4");
        Checks.assertEquals(u4.variant(), 2, "UUID RFC 4122 variant");

        System.out.println("API.TEXT.SCANNER_BASE64_UUID passed");
    }
}
