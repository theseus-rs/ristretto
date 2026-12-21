import java.io.*;
import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.*;

public class Test {
    static final class XorAsciiCharset extends Charset {
        XorAsciiCharset() {
            super("X-XOR-ASCII", new String[] { "X-XOR" });
        }

        @Override
        public boolean contains(Charset cs) {
            return cs instanceof XorAsciiCharset;
        }

        @Override
        public CharsetDecoder newDecoder() {
            return new CharsetDecoder(this, 1.0f, 1.0f) {
                @Override
                protected CoderResult decodeLoop(ByteBuffer in, CharBuffer out) {
                    while (in.hasRemaining()) {
                        if (!out.hasRemaining()) return CoderResult.OVERFLOW;
                        int b = (in.get() & 0xFF) ^ 0x5A;
                        if (b > 0x7F) {
                            in.position(in.position() - 1);
                            return CoderResult.malformedForLength(1);
                        }
                        out.put((char) b);
                    }
                    return CoderResult.UNDERFLOW;
                }
            };
        }

        @Override
        public CharsetEncoder newEncoder() {
            return new CharsetEncoder(this, 1.0f, 1.0f) {
                @Override
                protected CoderResult encodeLoop(CharBuffer in, ByteBuffer out) {
                    while (in.hasRemaining()) {
                        if (!out.hasRemaining()) return CoderResult.OVERFLOW;
                        char c = in.get();
                        if (c > 0x7F) {
                            in.position(in.position() - 1);
                            return CoderResult.unmappableForLength(1);
                        }
                        out.put((byte) (c ^ 0x5A));
                    }
                    return CoderResult.UNDERFLOW;
                }
            };
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. JEP 400 default charset is UTF-8 on JDK 18+
        System.out.println("DEFAULT_UTF8:" + Charset.defaultCharset().equals(StandardCharsets.UTF_8));

        // 2. Charset.forName(name, fallback)
        System.out.println("FALLBACK_VALID:" + Charset.forName("ISO-8859-1", StandardCharsets.UTF_8).name());
        System.out.println("FALLBACK_UNKNOWN:" + Charset.forName("NO_SUCH_CS_999", StandardCharsets.US_ASCII).name());
        System.out.println("FALLBACK_ILLEGAL:" + Charset.forName("bad name!", StandardCharsets.UTF_16BE).name());

        // 3. Custom Charset direct encode/decode and via Reader/Writer
        Charset xor = new XorAsciiCharset();
        String msg = "Hello-Charset-21!";
        ByteBuffer encoded = xor.encode(msg);
        byte[] raw = new byte[encoded.remaining()];
        encoded.get(raw);
        System.out.println("XOR_DIFFERS_PLAIN:" + !new String(raw, StandardCharsets.US_ASCII).equals(msg));
        System.out.println("XOR_DIRECT_RT:" + xor.decode(ByteBuffer.wrap(raw)).toString());

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (OutputStreamWriter osw = new OutputStreamWriter(baos, xor)) {
            osw.write(msg);
        }
        StringBuilder readBack = new StringBuilder();
        try (InputStreamReader isr = new InputStreamReader(new ByteArrayInputStream(baos.toByteArray()), xor)) {
            int ch;
            while ((ch = isr.read()) != -1) {
                readBack.append((char) ch);
            }
        }
        System.out.println("XOR_STREAM_RT:" + readBack.toString());
    }
}
