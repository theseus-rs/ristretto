import java.io.*;
import java.nio.charset.*;

public class Test {
    static class TrickleInputStream extends InputStream {
        private final byte[] data;
        private int pos = 0;
        TrickleInputStream(byte[] data) { this.data = data; }
        @Override
        public int read() {
            return pos < data.length ? (data[pos++] & 0xFF) : -1;
        }
        @Override
        public int read(byte[] b, int off, int len) {
            if (pos >= data.length) return -1;
            int n = Math.min(1, Math.min(len, data.length - pos));
            b[off] = data[pos++];
            return n;
        }
        @Override
        public int available() {
            return data.length - pos;
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. OutputStreamWriter with explicit CodingErrorAction.REPLACE and custom replacement
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        CharsetEncoder enc = StandardCharsets.US_ASCII.newEncoder()
                .onUnmappableCharacter(CodingErrorAction.REPLACE)
                .onMalformedInput(CodingErrorAction.REPLACE)
                .replaceWith(new byte[] { '#' });
        try (OutputStreamWriter w = new OutputStreamWriter(baos, enc)) {
            w.write("hi-\u4e2d-\uD83D\uDE00-end");
            w.flush();
        }
        System.out.println("WRITER_REPL:" + new String(baos.toByteArray(), StandardCharsets.US_ASCII));

        // 2. OutputStreamWriter with CodingErrorAction.REPORT throws UnmappableCharacterException
        CharsetEncoder reportEnc = StandardCharsets.US_ASCII.newEncoder()
                .onUnmappableCharacter(CodingErrorAction.REPORT);
        try (OutputStreamWriter w = new OutputStreamWriter(new ByteArrayOutputStream(), reportEnc)) {
            w.write("\u00e9");
            w.flush();
            System.out.println("WRITER_REPORT:OK");
        } catch (UnmappableCharacterException e) {
            System.out.println("WRITER_REPORT:UCE");
        }

        // 3. InputStreamReader over 1-byte trickle stream with valid + malformed UTF-8
        byte[] mixed = new byte[] {
            'A',
            (byte) 0xE4, (byte) 0xB8, (byte) 0xAD, // U+4E2D
            (byte) 0xFF,                           // malformed byte
            (byte) 0xF0, (byte) 0x9F, (byte) 0x98, (byte) 0x80, // U+1F600
            'Z'
        };
        CharsetDecoder replDec = StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPLACE)
                .replaceWith("?");
        StringBuilder sb = new StringBuilder();
        try (InputStreamReader r = new InputStreamReader(new TrickleInputStream(mixed), replDec)) {
            boolean readyBefore = r.ready();
            int ch;
            while ((ch = r.read()) != -1) {
                sb.append((char) ch);
            }
            System.out.println("READER_REPL:READY=" + readyBefore + ":VAL=" + sb.toString() + ":LEN=" + sb.length());
        }

        CharsetDecoder ignDec = StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.IGNORE);
        StringBuilder sbIgn = new StringBuilder();
        try (InputStreamReader r = new InputStreamReader(new TrickleInputStream(mixed), ignDec)) {
            int ch;
            while ((ch = r.read()) != -1) {
                sbIgn.append((char) ch);
            }
        }
        System.out.println("READER_IGN:" + sbIgn.toString() + ":LEN=" + sbIgn.length());

        CharsetDecoder repDec = StandardCharsets.UTF_8.newDecoder()
                .onMalformedInput(CodingErrorAction.REPORT);
        try (InputStreamReader r = new InputStreamReader(new TrickleInputStream(mixed), repDec)) {
            while (r.read() != -1) {}
            System.out.println("READER_REPORT:OK");
        } catch (MalformedInputException e) {
            System.out.println("READER_REPORT:MIE:" + e.getInputLength());
        }
    }
}
