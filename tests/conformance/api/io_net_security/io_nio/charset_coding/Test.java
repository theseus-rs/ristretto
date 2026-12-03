import java.nio.*;
import java.nio.charset.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        String sample = "Hello \u00E9 \u4E16\u754C \uD83D\uDE00";
        for (Charset cs : new Charset[]{StandardCharsets.UTF_8, StandardCharsets.UTF_16BE, StandardCharsets.UTF_16LE, StandardCharsets.UTF_16}) {
            ByteBuffer enc = cs.encode(sample);
            CharBuffer dec = cs.decode(enc);
            Checks.assertEquals(dec.toString(), sample, "round-trip " + cs.name());
        }

        // Malformed UTF-8 handling: REPORT vs REPLACE vs IGNORE
        byte[] badUtf8 = new byte[]{'A', (byte) 0xFF, 'B'};
        CharsetDecoder report = StandardCharsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPORT);
        Checks.assertThrows(MalformedInputException.class, () -> report.decode(ByteBuffer.wrap(badUtf8)), "REPORT throws MIE");

        CharsetDecoder replace = StandardCharsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.REPLACE)
            .replaceWith("?");
        Checks.assertEquals(replace.decode(ByteBuffer.wrap(badUtf8)).toString(), "A?B", "REPLACE");

        CharsetDecoder ignore = StandardCharsets.UTF_8.newDecoder()
            .onMalformedInput(CodingErrorAction.IGNORE);
        Checks.assertEquals(ignore.decode(ByteBuffer.wrap(badUtf8)).toString(), "AB", "IGNORE");

        // Unmappable character in US-ASCII
        CharsetEncoder asciiReport = StandardCharsets.US_ASCII.newEncoder()
            .onUnmappableCharacter(CodingErrorAction.REPORT);
        Checks.assertThrows(UnmappableCharacterException.class, () -> asciiReport.encode(CharBuffer.wrap("\u00E9")), "US-ASCII unmappable");

        System.out.println("API.IONIO.CHARSET_CODING passed");
    }
}
