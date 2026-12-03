import java.io.*;
import java.nio.charset.StandardCharsets;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // DataOutputStream / DataInputStream full primitives + modified UTF
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (DataOutputStream dos = new DataOutputStream(new BufferedOutputStream(baos))) {
            dos.writeBoolean(true);
            dos.writeByte(-7);
            dos.writeShort(12345);
            dos.writeChar('Ω');
            dos.writeInt(0x12345678);
            dos.writeLong(0x0102030405060708L);
            dos.writeFloat(1.5f);
            dos.writeDouble(3.25d);
            dos.writeUTF("hello \u00E9");
        }
        try (DataInputStream dis = new DataInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            Checks.assertTrue(dis.readBoolean(), "boolean");
            Checks.assertEquals(dis.readByte(), (byte) -7, "byte");
            Checks.assertEquals(dis.readShort(), (short) 12345, "short");
            Checks.assertEquals(dis.readChar(), 'Ω', "char");
            Checks.assertEquals(dis.readInt(), 0x12345678, "int");
            Checks.assertEquals(dis.readLong(), 0x0102030405060708L, "long");
            Checks.assertEquals(Float.floatToRawIntBits(dis.readFloat()), Float.floatToRawIntBits(1.5f), "float");
            Checks.assertEquals(Double.doubleToRawLongBits(dis.readDouble()), Double.doubleToRawLongBits(3.25d), "double");
            Checks.assertEquals(dis.readUTF(), "hello \u00E9", "UTF");
        }

        // PushbackInputStream + SequenceInputStream
        PushbackInputStream pbis = new PushbackInputStream(new ByteArrayInputStream("abc".getBytes(StandardCharsets.US_ASCII)), 2);
        int first = pbis.read();
        Checks.assertEquals(first, 'a', "read a");
        pbis.unread(first);
        Checks.assertEquals(pbis.read(), 'a', "unread a");

        SequenceInputStream seq = new SequenceInputStream(
            new ByteArrayInputStream("foo".getBytes(StandardCharsets.US_ASCII)),
            new ByteArrayInputStream("bar".getBytes(StandardCharsets.US_ASCII))
        );
        Checks.assertEquals(new String(Checks.readAllBytes(seq), StandardCharsets.US_ASCII), "foobar", "SequenceInputStream");

        // PipedInputStream / PipedOutputStream across threads
        final PipedOutputStream pos = new PipedOutputStream();
        final PipedInputStream pis = new PipedInputStream(pos);
        Thread writer = new Thread(() -> {
            try (Writer w = new OutputStreamWriter(pos, StandardCharsets.UTF_8)) {
                w.write("line1\nline2\n");
            } catch (IOException e) {
                throw new RuntimeException(e);
            }
        });
        writer.start();
        try (BufferedReader br = new BufferedReader(new InputStreamReader(pis, StandardCharsets.UTF_8))) {
            Checks.assertEquals(br.readLine(), "line1", "pipe line 1");
            Checks.assertEquals(br.readLine(), "line2", "pipe line 2");
            Checks.assertTrue(br.readLine() == null, "pipe EOF");
        }
        writer.join(5000);

        System.out.println("API.IONIO.STREAMS_READERS_WRITERS passed");
    }
}
