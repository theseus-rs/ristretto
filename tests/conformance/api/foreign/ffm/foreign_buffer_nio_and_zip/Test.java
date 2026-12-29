import java.io.InputStream;
import java.lang.foreign.FunctionDescriptor;
import java.lang.foreign.Linker;
import java.lang.foreign.MemorySegment;
import java.lang.foreign.SymbolLookup;
import java.lang.foreign.ValueLayout;
import java.lang.invoke.MethodHandle;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.DatagramChannel;
import java.nio.channels.FileChannel;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.zip.Adler32;
import java.util.zip.CRC32;
import java.util.zip.Deflater;
import java.util.zip.Inflater;

public class Test {
    public static final class ForeignClassTarget {
        public static int value() {
            return 1337;
        }
    }

    private static MethodHandle MALLOC;
    private static MethodHandle FREE;
    private static final List<MemorySegment> ALLOCATIONS = new ArrayList<>();

    static final class ForeignBufferLoader extends ClassLoader {
        ForeignBufferLoader() {
            super(null);
        }

        Class<?> load(String name, ByteBuffer buf) {
            return defineClass(name, buf, null);
        }
    }

    private static MemorySegment allocForeign(long size) throws Throwable {
        MemorySegment raw = (MemorySegment) MALLOC.invokeExact(size);
        if (raw.address() == 0L) {
            throw new OutOfMemoryError("malloc returned NULL");
        }
        ALLOCATIONS.add(raw);
        MemorySegment seg = raw.reinterpret(size);
        seg.fill((byte) 0);
        return seg;
    }

    private static MemorySegment allocForeignCopy(byte[] bytes) throws Throwable {
        MemorySegment seg = allocForeign(bytes.length);
        MemorySegment.copy(bytes, 0, seg, ValueLayout.JAVA_BYTE, 0, bytes.length);
        return seg;
    }

    private static byte[] readForeign(MemorySegment seg, int len) {
        byte[] out = new byte[len];
        MemorySegment.copy(seg, ValueLayout.JAVA_BYTE, 0, out, 0, len);
        return out;
    }

    private static void testFileChannel(byte[] pngPayload) throws Throwable {
        Path tmp = Files.createTempFile("ristretto-ffm-nio-", ".png");
        try (FileChannel ch = FileChannel.open(
                tmp,
                StandardOpenOption.CREATE,
                StandardOpenOption.READ,
                StandardOpenOption.WRITE,
                StandardOpenOption.TRUNCATE_EXISTING)) {
            MemorySegment srcSeg = allocForeignCopy(pngPayload);
            int written = ch.write(srcSeg.asByteBuffer());
            ch.force(false);
            byte[] onDisk = Files.readAllBytes(tmp);
            System.out.println("FFM_FILE_WRITE:" + written + ":eq=" + Arrays.equals(onDisk, pngPayload));

            MemorySegment dstSeg = allocForeign(pngPayload.length);
            ch.position(0L);
            ByteBuffer dstBuf = dstSeg.asByteBuffer();
            int readTotal = 0;
            while (dstBuf.hasRemaining()) {
                int n = ch.read(dstBuf);
                if (n <= 0) {
                    break;
                }
                readTotal += n;
            }
            System.out.println("FFM_FILE_READ:" + readTotal + ":eq="
                + Arrays.equals(readForeign(dstSeg, pngPayload.length), pngPayload));

            MemorySegment patchSrc = allocForeignCopy("PNGCHUNK".getBytes(StandardCharsets.UTF_8));
            MemorySegment patchDst = allocForeign(8);
            int pw = ch.write(patchSrc.asByteBuffer(), 8L);
            int pr = ch.read(patchDst.asByteBuffer(), 8L);
            System.out.println("FFM_FILE_POS:" + pw + ":" + pr + ":"
                + new String(readForeign(patchDst, 8), StandardCharsets.UTF_8));

            MemorySegment v1 = allocForeignCopy("HEAD".getBytes(StandardCharsets.UTF_8));
            MemorySegment v2 = allocForeignCopy("TAIL99".getBytes(StandardCharsets.UTF_8));
            MemorySegment r1 = allocForeign(4);
            MemorySegment r2 = allocForeign(6);
            ch.truncate(0L);
            ch.position(0L);
            long vw = ch.write(new ByteBuffer[] { v1.asByteBuffer(), v2.asByteBuffer() });
            ch.position(0L);
            long vr = ch.read(new ByteBuffer[] { r1.asByteBuffer(), r2.asByteBuffer() });
            String vec = new String(readForeign(r1, 4), StandardCharsets.UTF_8)
                + new String(readForeign(r2, 6), StandardCharsets.UTF_8);
            System.out.println("FFM_FILE_VEC:" + vw + ":" + vr + ":" + vec);
        } finally {
            Files.deleteIfExists(tmp);
        }
    }

    private static void testSocketAndDatagram() throws Throwable {
        byte[] msg = "ffm-socket-foreign-buffer".getBytes(StandardCharsets.UTF_8);
        MemorySegment sendSeg = allocForeignCopy(msg);
        MemorySegment recvSeg = allocForeign(msg.length);
        try (ServerSocketChannel server = ServerSocketChannel.open()) {
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            try (SocketChannel client = SocketChannel.open(server.getLocalAddress());
                 SocketChannel accepted = server.accept()) {
                ByteBuffer sendBuf = sendSeg.asByteBuffer();
                while (sendBuf.hasRemaining()) {
                    client.write(sendBuf);
                }
                ByteBuffer recvBuf = recvSeg.asByteBuffer();
                while (recvBuf.hasRemaining()) {
                    if (accepted.read(recvBuf) < 0) {
                        break;
                    }
                }
                System.out.println("FFM_SOCK:" + Arrays.equals(readForeign(recvSeg, msg.length), msg));
            }
        }

        byte[] pkt = "ffm-datagram-foreign".getBytes(StandardCharsets.UTF_8);
        MemorySegment udpSend = allocForeignCopy(pkt);
        MemorySegment udpRecv = allocForeign(64);
        try (DatagramChannel rx = DatagramChannel.open();
             DatagramChannel tx = DatagramChannel.open()) {
            rx.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            tx.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            int sent = tx.send(udpSend.asByteBuffer(), rx.getLocalAddress());
            ByteBuffer rxBuf = udpRecv.asByteBuffer();
            rx.receive(rxBuf);
            int gotLen = rxBuf.position();
            System.out.println("FFM_UDP:" + sent + ":" + gotLen + ":eq="
                + Arrays.equals(readForeign(udpRecv, gotLen), pkt));
        }
    }

    private static void testZipAndChecksums() throws Throwable {
        byte[] plain = ("foreign-zip-dictionary-payload-repeating-".repeat(8)).getBytes(StandardCharsets.UTF_8);
        byte[] dict = "foreign-zip-dictionary-payload-".getBytes(StandardCharsets.UTF_8);

        MemorySegment inSeg = allocForeignCopy(plain);
        MemorySegment compSeg = allocForeign(plain.length * 2L);
        MemorySegment outSeg = allocForeign(plain.length);
        MemorySegment dictSeg = allocForeignCopy(dict);

        // 1. Buffer -> Buffer with foreign direct-buffer dictionary
        Deflater def1 = new Deflater();
        try {
            def1.setDictionary(dictSeg.asByteBuffer());
            def1.setInput(inSeg.asByteBuffer());
            def1.finish();
            ByteBuffer compBuf = compSeg.asByteBuffer();
            int compLen = def1.deflate(compBuf);

            Inflater inf1 = new Inflater();
            try {
                ByteBuffer compSlice = compSeg.asSlice(0, compLen).asByteBuffer();
                inf1.setInput(compSlice);
                ByteBuffer outBuf = outSeg.asByteBuffer();
                int r1 = inf1.inflate(outBuf);
                boolean neededDict = inf1.needsDictionary();
                if (neededDict) {
                    inf1.setDictionary(dictSeg.asByteBuffer());
                    r1 += inf1.inflate(outBuf);
                }
                System.out.println("FFM_ZIP_BUF_BUF:" + neededDict + ":"
                    + Arrays.equals(readForeign(outSeg, r1), plain));
            } finally {
                inf1.end();
            }
        } finally {
            def1.end();
        }

        // 2. Buffer -> byte[] (Deflater) and byte[] -> Buffer (Inflater)
        Deflater def2 = new Deflater();
        byte[] compArr = new byte[plain.length * 2];
        int compArrLen;
        try {
            def2.setInput(inSeg.asByteBuffer());
            def2.finish();
            compArrLen = def2.deflate(compArr);
        } finally {
            def2.end();
        }
        MemorySegment outSeg2 = allocForeign(plain.length);
        Inflater inf2 = new Inflater();
        try {
            inf2.setInput(compArr, 0, compArrLen);
            int n = inf2.inflate(outSeg2.asByteBuffer());
            System.out.println("FFM_ZIP_MIXED_1:" + Arrays.equals(readForeign(outSeg2, n), plain));
        } finally {
            inf2.end();
        }

        // 3. byte[] -> Buffer (Deflater) and Buffer -> byte[] (Inflater)
        MemorySegment compSeg3 = allocForeign(plain.length * 2L);
        Deflater def3 = new Deflater();
        int compLen3;
        try {
            def3.setInput(plain);
            def3.finish();
            compLen3 = def3.deflate(compSeg3.asByteBuffer());
        } finally {
            def3.end();
        }
        byte[] outArr3 = new byte[plain.length];
        Inflater inf3 = new Inflater();
        try {
            inf3.setInput(compSeg3.asSlice(0, compLen3).asByteBuffer());
            int n = inf3.inflate(outArr3);
            System.out.println("FFM_ZIP_MIXED_2:" + Arrays.equals(Arrays.copyOf(outArr3, n), plain));
        } finally {
            inf3.end();
        }

        // 4. CRC32 & Adler32 on sliced foreign buffer
        CRC32 crcArr = new CRC32();
        crcArr.update(plain, 5, plain.length - 10);
        CRC32 crcBuf = new CRC32();
        ByteBuffer slice = inSeg.asByteBuffer();
        slice.position(5).limit(plain.length - 5);
        crcBuf.update(slice);

        Adler32 adlerArr = new Adler32();
        adlerArr.update(plain, 5, plain.length - 10);
        Adler32 adlerBuf = new Adler32();
        slice.position(5).limit(plain.length - 5);
        adlerBuf.update(slice);

        System.out.println("FFM_CRC32:" + (crcArr.getValue() == crcBuf.getValue()));
        System.out.println("FFM_ADLER32:" + (adlerArr.getValue() == adlerBuf.getValue()));
    }

    private static void testClassLoaderDefine() throws Throwable {
        byte[] classBytes;
        try (InputStream in = Test.class.getResourceAsStream("Test$ForeignClassTarget.class")) {
            if (in == null) {
                throw new AssertionError("missing Test$ForeignClassTarget.class");
            }
            classBytes = in.readAllBytes();
        }
        MemorySegment classSeg = allocForeignCopy(classBytes);
        ForeignBufferLoader loader = new ForeignBufferLoader();
        Class<?> cls = loader.load("Test$ForeignClassTarget", classSeg.asByteBuffer());
        Method m = cls.getMethod("value");
        System.out.println("FFM_DEFINE_CLASS:" + cls.getName() + ":" + m.invoke(null));
    }

    public static void main(String[] args) throws Throwable {
        Linker linker = Linker.nativeLinker();
        SymbolLookup stdlib = linker.defaultLookup();
        MALLOC = linker.downcallHandle(
            stdlib.find("malloc").orElseThrow(),
            FunctionDescriptor.of(ValueLayout.ADDRESS, ValueLayout.JAVA_LONG)
        );
        FREE = linker.downcallHandle(
            stdlib.find("free").orElseThrow(),
            FunctionDescriptor.ofVoid(ValueLayout.ADDRESS)
        );

        byte[] pngPayload = new byte[] {
            (byte) 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
            0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
            0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, (byte) 0x88
        };

        try {
            testFileChannel(pngPayload);
            testSocketAndDatagram();
            testZipAndChecksums();
            testClassLoaderDefine();
        } finally {
            for (MemorySegment raw : ALLOCATIONS) {
                FREE.invokeExact(raw);
            }
            ALLOCATIONS.clear();
        }
    }
}
