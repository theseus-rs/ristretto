import java.nio.charset.Charset;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;

public class Test {
    private static String toHex(byte[] bytes) {
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < bytes.length; i++) {
            if (i > 0) sb.append(' ');
            sb.append(String.format("%02x", bytes[i] & 0xFF));
        }
        return sb.toString();
    }

    public static void main(String[] args) {
        String sample = "A\u00e9\u4e2d\uD83D\uDE00";

        // 1. UTF-16 emits BE BOM (FE FF) and detects both BE and LE BOMs
        byte[] utf16 = sample.getBytes(StandardCharsets.UTF_16);
        System.out.println("UTF16_BOM:" + toHex(Arrays.copyOf(utf16, 2)) + "|LEN=" + utf16.length);
        System.out.println("UTF16_RT:" + new String(utf16, StandardCharsets.UTF_16).equals(sample));

        byte[] leBody = sample.getBytes(StandardCharsets.UTF_16LE);
        byte[] leWithBom = new byte[leBody.length + 2];
        leWithBom[0] = (byte) 0xFF;
        leWithBom[1] = (byte) 0xFE;
        System.arraycopy(leBody, 0, leWithBom, 2, leBody.length);
        System.out.println("UTF16_LE_BOM_DETECT:" + new String(leWithBom, StandardCharsets.UTF_16).equals(sample));

        // 2. UTF-16BE preserves explicit leading U+FEFF as character rather than stripping BOM
        String withZwnbsp = "\uFEFF" + "hi";
        byte[] beBytes = withZwnbsp.getBytes(StandardCharsets.UTF_16BE);
        String beDecoded = new String(beBytes, StandardCharsets.UTF_16BE);
        System.out.println("UTF16BE_KEEP_BOM:" + (beDecoded.length() == 3 && beDecoded.charAt(0) == '\uFEFF'));

        // 3. UTF-32, UTF-32BE, UTF-32LE round-trips (4 bytes per code point -> 4 code points = 16 bytes)
        for (String name : new String[] { "UTF-32", "UTF-32BE", "UTF-32LE" }) {
            Charset cs = Charset.forName(name);
            byte[] encoded = sample.getBytes(cs);
            String decoded = new String(encoded, cs);
            System.out.println(name + ":LEN=" + encoded.length + "|EQ=" + decoded.equals(sample));
        }
        // Check exact UTF-32BE representation of U+1F600 (00 01 f6 00)
        byte[] emoji32be = "\uD83D\uDE00".getBytes(Charset.forName("UTF-32BE"));
        byte[] emoji32le = "\uD83D\uDE00".getBytes(Charset.forName("UTF-32LE"));
        System.out.println("EMOJI_32BE:" + toHex(emoji32be));
        System.out.println("EMOJI_32LE:" + toHex(emoji32le));
    }
}
