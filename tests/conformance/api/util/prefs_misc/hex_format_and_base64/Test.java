import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Base64;
import java.util.HexFormat;

public class Test {
    public static void main(String[] args) {
        byte[] sample = new byte[] { 0x00, 0x0F, (byte) 0xA5, (byte) 0xFF, 0x42 };

        String b64 = Base64.getEncoder().encodeToString(sample);
        String b64Url = Base64.getUrlEncoder().withoutPadding().encodeToString(sample);
        System.out.println("B64:" + b64 + "|EQ:" + Arrays.equals(sample, Base64.getDecoder().decode(b64)));
        System.out.println("B64URL:" + b64Url + "|EQ:" + Arrays.equals(sample, Base64.getUrlDecoder().decode(b64Url)));

        try {
            Base64.getDecoder().decode("@@@invalid@@@");
            System.out.println("BAD_B64:UNEXPECTED_OK");
        } catch (IllegalArgumentException e) {
            System.out.println("BAD_B64:IAE");
        }

        HexFormat hf = HexFormat.ofDelimiter(":").withUpperCase().withPrefix("0x");
        String formatted = hf.formatHex(sample);
        System.out.println("HEX:" + formatted);
        System.out.println("HEX_EQ:" + Arrays.equals(sample, hf.parseHex(formatted)));
        System.out.println("HEX_INT:" + HexFormat.of().toHexDigits(0xCAFEBABE) + "|" + HexFormat.fromHexDigits("7f"));

        String mime = Base64.getMimeEncoder(16, "\n".getBytes(StandardCharsets.US_ASCII))
                .encodeToString("conformance-mime-wrapping-test-data".getBytes(StandardCharsets.UTF_8));
        System.out.println("MIME_LINES:" + mime.split("\n").length);
    }
}
