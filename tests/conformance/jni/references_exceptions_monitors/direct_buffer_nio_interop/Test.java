import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.DatagramChannel;
import java.nio.channels.FileChannel;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.nio.channels.WritableByteChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.Arrays;
import java.util.zip.Adler32;
import java.util.zip.CRC32;

public class Test {
    public static final class DynamicTarget {
        public static int answer() {
            return 42;
        }
    }

    static {
        System.loadLibrary("jni_direct_nio");
    }

    private static native ByteBuffer createFilledDirectBuffer(byte[] data);
    private static native ByteBuffer createZeroDirectBuffer(int size);
    private static native int invokeWriteCallback(byte[] data, WritableByteChannel channel);
    private static native byte[] readNativeBytes(ByteBuffer buf, int len);
    private static native void freeDirectBuffer(ByteBuffer buf);

    static final class DirectBufferClassLoader extends ClassLoader {
        DirectBufferClassLoader(ClassLoader parent) {
            super(parent);
        }

        Class<?> defineFromBuffer(String name, ByteBuffer buf) {
            return defineClass(name, buf, null);
        }
    }

    private static byte[] readResourceBytes(String resourceName) throws Exception {
        InputStream in = Test.class.getResourceAsStream(resourceName);
        if (in == null) {
            throw new AssertionError("missing resource: " + resourceName);
        }
        try {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] chunk = new byte[4096];
            int n;
            while ((n = in.read(chunk)) != -1) {
                out.write(chunk, 0, n);
            }
            return out.toByteArray();
        } finally {
            in.close();
        }
    }

    private static void testFileChannel(byte[] pngPayload) throws Exception {
        Path tmp = Files.createTempFile("ristretto-jni-nio-", ".png");
        ByteBuffer cRead = createZeroDirectBuffer(pngPayload.length);
        ByteBuffer cPatch = createFilledDirectBuffer("PATCHED!".getBytes(StandardCharsets.UTF_8));
        ByteBuffer cPatchRead = createZeroDirectBuffer(8);
        ByteBuffer cVec1 = createFilledDirectBuffer("ABCD".getBytes(StandardCharsets.UTF_8));
        ByteBuffer cVec2 = createFilledDirectBuffer("EFGH12".getBytes(StandardCharsets.UTF_8));
        ByteBuffer cOut1 = createZeroDirectBuffer(4);
        ByteBuffer cOut2 = createZeroDirectBuffer(6);
        try {
            // 1. Write PNG header + payload from a C-to-Java callback (mirrors native image encoders).
            FileChannel ch = FileChannel.open(
                tmp,
                StandardOpenOption.CREATE,
                StandardOpenOption.READ,
                StandardOpenOption.WRITE,
                StandardOpenOption.TRUNCATE_EXISTING
            );
            try {
                int written = invokeWriteCallback(pngPayload, ch);
                ch.force(false);
                byte[] diskBytes = Files.readAllBytes(tmp);
                System.out.println("FILE_CB_WRITE:" + written + ":eq=" + Arrays.equals(diskBytes, pngPayload));

                // 2. Scalar read back into a C-allocated direct buffer.
                ch.position(0);
                int totalRead = 0;
                while (cRead.hasRemaining()) {
                    int n = ch.read(cRead);
                    if (n <= 0) {
                        break;
                    }
                    totalRead += n;
                }
                byte[] cReadNative = readNativeBytes(cRead, pngPayload.length);
                System.out.println("FILE_READ:" + totalRead + ":eq=" + Arrays.equals(cReadNative, pngPayload));

                // 3. Positioned pwrite/pread at offset 8.
                int pwritten = ch.write(cPatch, 8L);
                int pread = ch.read(cPatchRead, 8L);
                String patchStr = new String(readNativeBytes(cPatchRead, 8), StandardCharsets.UTF_8);
                System.out.println("FILE_POS:" + pwritten + ":" + pread + ":" + patchStr);

                // 4. Gathering write / scattering read.
                ch.truncate(0L);
                ch.position(0L);
                long vwritten = ch.write(new ByteBuffer[] { cVec1, cVec2 });
                ch.position(0L);
                long vread = ch.read(new ByteBuffer[] { cOut1, cOut2 });
                String vecStr = new String(readNativeBytes(cOut1, 4), StandardCharsets.UTF_8)
                    + new String(readNativeBytes(cOut2, 6), StandardCharsets.UTF_8);
                System.out.println("FILE_VEC:" + vwritten + ":" + vread + ":" + vecStr);
            } finally {
                ch.close();
            }
        } finally {
            freeDirectBuffer(cRead);
            freeDirectBuffer(cPatch);
            freeDirectBuffer(cPatchRead);
            freeDirectBuffer(cVec1);
            freeDirectBuffer(cVec2);
            freeDirectBuffer(cOut1);
            freeDirectBuffer(cOut2);
            Files.deleteIfExists(tmp);
        }
    }

    private static void testSocketChannel() throws Exception {
        byte[] msg = "jni-socket-payload-12345".getBytes(StandardCharsets.UTF_8);
        ByteBuffer cSend = createFilledDirectBuffer(msg);
        ByteBuffer cRecv = createZeroDirectBuffer(msg.length);
        ByteBuffer cV1 = createFilledDirectBuffer("VEC-".getBytes(StandardCharsets.UTF_8));
        ByteBuffer cV2 = createFilledDirectBuffer("SOCK!".getBytes(StandardCharsets.UTF_8));
        ByteBuffer cR1 = createZeroDirectBuffer(4);
        ByteBuffer cR2 = createZeroDirectBuffer(5);
        ServerSocketChannel server = ServerSocketChannel.open();
        SocketChannel client = null;
        SocketChannel accepted = null;
        try {
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            client = SocketChannel.open(server.getLocalAddress());
            accepted = server.accept();

            while (cSend.hasRemaining()) {
                client.write(cSend);
            }
            while (cRecv.hasRemaining()) {
                if (accepted.read(cRecv) < 0) {
                    break;
                }
            }
            byte[] gotScalar = readNativeBytes(cRecv, msg.length);
            System.out.println("SOCK_SCALAR:" + Arrays.equals(gotScalar, msg));

            ByteBuffer[] outVec = new ByteBuffer[] { cV1, cV2 };
            while (cV1.hasRemaining() || cV2.hasRemaining()) {
                client.write(outVec);
            }
            ByteBuffer[] inVec = new ByteBuffer[] { cR1, cR2 };
            while (cR1.hasRemaining() || cR2.hasRemaining()) {
                if (accepted.read(inVec) < 0) {
                    break;
                }
            }
            String gotVec = new String(readNativeBytes(cR1, 4), StandardCharsets.UTF_8)
                + new String(readNativeBytes(cR2, 5), StandardCharsets.UTF_8);
            System.out.println("SOCK_VEC:" + gotVec);
        } finally {
            if (accepted != null) accepted.close();
            if (client != null) client.close();
            server.close();
            freeDirectBuffer(cSend);
            freeDirectBuffer(cRecv);
            freeDirectBuffer(cV1);
            freeDirectBuffer(cV2);
            freeDirectBuffer(cR1);
            freeDirectBuffer(cR2);
        }
    }

    private static void testDatagramChannel() throws Exception {
        byte[] pkt = "jni-udp-datagram-hello".getBytes(StandardCharsets.UTF_8);
        ByteBuffer cSend = createFilledDirectBuffer(pkt);
        ByteBuffer cRecv = createZeroDirectBuffer(64);
        DatagramChannel receiver = DatagramChannel.open();
        DatagramChannel sender = DatagramChannel.open();
        try {
            receiver.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            sender.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            int sent = sender.send(cSend, receiver.getLocalAddress());
            receiver.receive(cRecv);
            int receivedLen = cRecv.position();
            byte[] got = readNativeBytes(cRecv, receivedLen);
            System.out.println("UDP:" + sent + ":" + receivedLen + ":eq=" + Arrays.equals(got, pkt));
        } finally {
            sender.close();
            receiver.close();
            freeDirectBuffer(cSend);
            freeDirectBuffer(cRecv);
        }
    }

    private static void testChecksums(byte[] data) {
        ByteBuffer cBuf = createFilledDirectBuffer(data);
        try {
            CRC32 arrCrc = new CRC32();
            arrCrc.update(data, 3, data.length - 5);
            CRC32 bufCrc = new CRC32();
            cBuf.position(3);
            cBuf.limit(data.length - 2);
            bufCrc.update(cBuf);

            Adler32 arrAdler = new Adler32();
            arrAdler.update(data, 3, data.length - 5);
            Adler32 bufAdler = new Adler32();
            cBuf.position(3);
            cBuf.limit(data.length - 2);
            bufAdler.update(cBuf);

            System.out.println("CRC32_MATCH:" + (arrCrc.getValue() == bufCrc.getValue()));
            System.out.println("ADLER32_MATCH:" + (arrAdler.getValue() == bufAdler.getValue()));
        } finally {
            freeDirectBuffer(cBuf);
        }
    }

    private static void testClassLoaderDefine() throws Exception {
        byte[] classBytes = readResourceBytes("Test$DynamicTarget.class");
        ByteBuffer cClassBuf = createFilledDirectBuffer(classBytes);
        try {
            DirectBufferClassLoader loader = new DirectBufferClassLoader(null);
            Class<?> defined = loader.defineFromBuffer("Test$DynamicTarget", cClassBuf);
            Method m = defined.getMethod("answer");
            Object result = m.invoke(null);
            System.out.println("DEFINE_CLASS:" + defined.getName() + ":" + result);
        } finally {
            freeDirectBuffer(cClassBuf);
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] pngPayload = new byte[] {
            (byte) 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08
        };
        testFileChannel(pngPayload);
        testSocketChannel();
        testDatagramChannel();
        testChecksums(pngPayload);
        testClassLoaderDefine();
    }
}
