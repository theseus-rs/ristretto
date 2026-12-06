import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.nio.CharBuffer;
import java.nio.charset.CharsetDecoder;
import java.nio.charset.CharsetEncoder;
import java.nio.charset.CoderResult;
import java.nio.charset.StandardCharsets;

public class Test {
    public static void main(String[] args) {
        String text = "A\u00E9\u4E2D\uD83D\uDE00Z";
        // Encode 1 char at a time so surrogate pair spans calls.
        CharsetEncoder enc = StandardCharsets.UTF_8.newEncoder();
        ByteArrayOutputStream encoded = new ByteArrayOutputStream();
        ByteBuffer out = ByteBuffer.allocate(8);
        CharBuffer carry = CharBuffer.allocate(2);
        carry.flip();
        for (int i = 0; i < text.length(); i++) {
            CharBuffer in = CharBuffer.allocate(carry.remaining() + 1);
            in.put(carry);
            in.put(text.charAt(i));
            in.flip();
            out.clear();
            enc.encode(in, out, i == text.length() - 1);
            out.flip();
            while (out.hasRemaining()) {
                encoded.write(out.get());
            }
            carry.clear();
            carry.put(in);
            carry.flip();
        }
        out.clear();
        enc.flush(out);
        out.flip();
        while (out.hasRemaining()) {
            encoded.write(out.get());
        }

        byte[] bytes = encoded.toByteArray();
        System.out.println("ENC_LEN:" + bytes.length);

        // Decode 1 byte at a time so multi-byte UTF-8 sequences span calls.
        CharsetDecoder dec = StandardCharsets.UTF_8.newDecoder();
        StringBuilder decoded = new StringBuilder();
        CharBuffer cout = CharBuffer.allocate(8);
        ByteBuffer bcarry = ByteBuffer.allocate(8);
        bcarry.flip();
        for (int i = 0; i < bytes.length; i++) {
            ByteBuffer bin = ByteBuffer.allocate(bcarry.remaining() + 1);
            bin.put(bcarry);
            bin.put(bytes[i]);
            bin.flip();
            cout.clear();
            CoderResult res = dec.decode(bin, cout, i == bytes.length - 1);
            if (res.isError()) {
                throw new AssertionError("decode error: " + res);
            }
            cout.flip();
            decoded.append(cout);
            bcarry.clear();
            bcarry.put(bin);
            bcarry.flip();
        }
        cout.clear();
        dec.flush(cout);
        cout.flip();
        decoded.append(cout);
        System.out.println("ROUNDTRIP_EQ:" + text.equals(decoded.toString()));
    }
}
