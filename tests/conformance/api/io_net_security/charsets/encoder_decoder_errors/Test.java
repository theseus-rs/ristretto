import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.CharacterCodingException;
import java.nio.charset.CharsetDecoder;
import java.nio.charset.CharsetEncoder;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;

public class Test {
    public static void main(String[] args) throws Exception {
        byte[] badUtf8 = new byte[] { 'A', (byte) 0xFF, (byte) 0xFE, 'B' };

        CharsetDecoder reportDec = StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT);
        try {
            reportDec.decode(ByteBuffer.wrap(badUtf8));
            System.out.println("REPORT:UNEXPECTED_OK");
        } catch (CharacterCodingException e) {
            System.out.println("REPORT:" + e.getClass().getSimpleName());
        }

        CharsetDecoder ignoreDec = StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.IGNORE);
        System.out.println("IGNORE:" + ignoreDec.decode(ByteBuffer.wrap(badUtf8)).toString());

        CharsetDecoder replaceDec = StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPLACE)
                .replaceWith("?");
        System.out.println("REPLACE:" + replaceDec.decode(ByteBuffer.wrap(badUtf8)).toString());

        // Unmappable character in US-ASCII
        String nonAscii = "a\u00E9z";
        CharsetEncoder asciiRep = StandardCharsets.US_ASCII.newEncoder()
                .onUnmappableCharacter(CodingErrorAction.REPLACE)
                .replaceWith(new byte[] { '*' });
        ByteBuffer enc = asciiRep.encode(CharBuffer.wrap(nonAscii));
        byte[] out = new byte[enc.remaining()];
        enc.get(out);
        System.out.println("ASCII_REP:" + new String(out, StandardCharsets.US_ASCII));

        // Lone surrogate encoding under REPORT
        CharsetEncoder loneEnc = StandardCharsets.UTF_8.newEncoder()
                .onMalformedInput(CodingErrorAction.REPORT);
        try {
            loneEnc.encode(CharBuffer.wrap("\uD800"));
            System.out.println("LONE_SURR:UNEXPECTED_OK");
        } catch (CharacterCodingException e) {
            System.out.println("LONE_SURR:" + e.getClass().getSimpleName());
        }
    }
}
