import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.*;

public class Test {
    public static void main(String[] args) throws Exception {
        Charset ascii = StandardCharsets.US_ASCII;
        Charset latin1 = StandardCharsets.ISO_8859_1;
        Charset utf8 = StandardCharsets.UTF_8;

        // 1. Charset.contains hierarchy
        System.out.println("CONTAINS:"
                + utf8.contains(ascii) + ","
                + utf8.contains(latin1) + ","
                + latin1.contains(ascii) + ","
                + ascii.contains(latin1));

        // 2. Encoder capabilities
        CharsetEncoder asciiEnc = ascii.newEncoder();
        CharsetEncoder latinEnc = latin1.newEncoder();
        CharsetEncoder utf8Enc = utf8.newEncoder();
        System.out.println("CAN_ENC_ASCII:"
                + asciiEnc.canEncode('Z') + ","
                + asciiEnc.canEncode('\u00e9') + ","
                + asciiEnc.canEncode("abc") + ","
                + asciiEnc.canEncode("caf\u00e9"));
        System.out.println("CAN_ENC_LATIN1:"
                + latinEnc.canEncode('\u00e9') + ","
                + latinEnc.canEncode('\u4e2d'));
        System.out.println("CAN_ENC_UTF8:"
                + utf8Enc.canEncode("\uD83D\uDE00") + ","
                + utf8Enc.canEncode("\uD83D")); // lone high surrogate

        // 3. Replacement validation
        System.out.println("LEGAL_REPL_ASCII:"
                + asciiEnc.isLegalReplacement(new byte[] { '?' }) + ","
                + asciiEnc.isLegalReplacement(new byte[] { (byte) 0xFF }));
        System.out.println("LEGAL_REPL_UTF8:"
                + utf8Enc.isLegalReplacement(new byte[] { (byte) 0xEF, (byte) 0xBF, (byte) 0xBD }) + ","
                + utf8Enc.isLegalReplacement(new byte[] { (byte) 0xFF }));

        asciiEnc.onUnmappableCharacter(CodingErrorAction.REPLACE);
        asciiEnc.replaceWith(new byte[] { '!' });
        ByteBuffer out = asciiEnc.encode(CharBuffer.wrap("a\u4e2db"));
        byte[] res = new byte[out.remaining()];
        out.get(res);
        System.out.println("CUSTOM_REPL:" + new String(res, ascii));

        try {
            asciiEnc.replaceWith(new byte[] { (byte) 0x80 });
            System.out.println("ILLEGAL_REPL:OK");
        } catch (IllegalArgumentException e) {
            System.out.println("ILLEGAL_REPL:IAE");
        }

        // 4. Average / max bytes per char sanity
        System.out.println("METRICS_OK:"
                + (asciiEnc.maxBytesPerChar() == 1.0f && latinEnc.maxBytesPerChar() == 1.0f && utf8Enc.maxBytesPerChar() >= 3.0f));

        // 5. Aliases & forName exceptions
        System.out.println("ALIAS_UTF8:" + Charset.forName("utf8").equals(utf8) + "," + utf8.aliases().contains("UTF8"));
        try {
            Charset.forName("NO_SUCH_CHARSET_XYZ");
            System.out.println("UNSUP:OK");
        } catch (UnsupportedCharsetException e) {
            System.out.println("UNSUP:UCE");
        }
        try {
            Charset.forName("bad name!");
            System.out.println("ILLEGAL_NAME:OK");
        } catch (IllegalCharsetNameException e) {
            System.out.println("ILLEGAL_NAME:ICNE");
        }
    }
}
