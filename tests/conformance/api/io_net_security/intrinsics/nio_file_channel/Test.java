import java.nio.ByteBuffer;
import java.util.Arrays;
import support.Checks;
import java.nio.channels.FileChannel;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
public class Test {
    static void checkVectorRanges(Path file) throws Exception {
        try (FileChannel channel = FileChannel.open(file, StandardOpenOption.READ, StandardOpenOption.WRITE,
                StandardOpenOption.TRUNCATE_EXISTING)) {
            ByteBuffer skipped = ByteBuffer.wrap(new byte[]{91});
            ByteBuffer head = ByteBuffer.allocateDirect(5);
            head.put(new byte[]{0, 11, 12, 13, 0});
            head.position(1); head.limit(4);
            ByteBuffer tail = ByteBuffer.wrap(new byte[]{14, 15}).asReadOnlyBuffer();
            ByteBuffer[] sources = {skipped, head, ByteBuffer.allocate(0), tail, skipped};
            while (head.hasRemaining() || tail.hasRemaining()) {
                Checks.assertTrue(channel.write(sources, 1, 3) > 0, "gathering regular file write");
            }
            Checks.assertEquals(5L, channel.position(), "shared position after gather");
            channel.position(0);
            ByteBuffer first = ByteBuffer.wrap(new byte[]{99, 99, 99});
            first.position(1);
            ByteBuffer last = ByteBuffer.allocateDirect(5);
            last.position(1);
            ByteBuffer[] destinations = {skipped, first, ByteBuffer.allocate(0), last, skipped};
            Checks.assertEquals(0L, channel.read(destinations, 2, 1), "empty scatter");
            Checks.assertEquals(0L, channel.position(), "empty scatter preserves file position");
            long read = 0;
            for (long n; (n = channel.read(destinations, 1, 3)) != -1; ) {
                Checks.assertTrue(n > 0, "scattering regular file read");
                read += n;
            }
            Checks.assertEquals(5L, read, "partial last buffer at EOF");
            Checks.assertTrue(Arrays.equals(new byte[]{99,11,12}, first.array()), "heap destination");
            Checks.assertEquals(4, last.position(), "direct destination position");
            Checks.assertEquals(13, (int) last.get(1), "direct first byte");
            Checks.assertEquals(15, (int) last.get(3), "direct last byte");
            Checks.assertEquals(0, skipped.position(), "buffers outside selected range untouched");
        }
    }
    static void checkTransfers(Path source) throws Exception {
        Files.write(source, "0123456789".getBytes(StandardCharsets.US_ASCII));
        Path target = Files.createTempFile("ristretto-transfer", ".tmp");
        try (FileChannel input = FileChannel.open(source, StandardOpenOption.READ);
             FileChannel output = FileChannel.open(target, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
            input.position(6);
            long count = 0;
            while (count < 4) {
                long n = input.transferTo(1 + count, 4 - count, output);
                Checks.assertTrue(n > 0, "file-to-file transfer makes progress");
                count += n;
            }
            Checks.assertEquals(6L, input.position(), "transferTo keeps source position");
            Checks.assertEquals(4L, output.position(), "transferTo advances destination");
            count = 0;
            while (count < 4) {
                long n = output.transferFrom(input, 1 + count, 6 - count);
                Checks.assertTrue(n > 0, "file transfer before EOF");
                count += n;
            }
            Checks.assertEquals(0L, output.transferFrom(input, 0, 2), "transferFrom at EOF");
            Checks.assertEquals(10L, input.position(), "transferFrom consumes source");
            Checks.assertEquals(4L, output.position(), "transferFrom keeps destination position");
            Checks.assertEquals("16789", new String(Files.readAllBytes(target), StandardCharsets.US_ASCII), "overlapping writes");

            try (ServerSocketChannel server = ServerSocketChannel.open()) {
                server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
                try (SocketChannel writer = SocketChannel.open(server.getLocalAddress());
                     SocketChannel reader = server.accept()) {
                    long sent = 0;
                    while (sent < 5) {
                        long n = input.transferTo(2 + sent, 5 - sent, writer);
                        Checks.assertTrue(n > 0, "transfer to blocking socket");
                        sent += n;
                    }
                    writer.shutdownOutput();
                    long received = 0;
                    while (received < 5) {
                        long n = output.transferFrom(reader, 5 + received, 5 - received);
                        Checks.assertTrue(n > 0, "transfer from blocking socket");
                        received += n;
                    }
                    Checks.assertEquals(0L, output.transferFrom(reader, 10, 1), "socket EOF");
                }
            }
            Checks.assertEquals("1678923456", new String(Files.readAllBytes(target), StandardCharsets.US_ASCII),
                    "file and socket transfer bytes");
        } finally { Files.deleteIfExists(target); }
    }
    public static void main(String[] args) throws Exception {
        Path p = Files.createTempFile("ristretto-fc-", ".tmp");
        try {
            try (FileChannel fc = FileChannel.open(p, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
                fc.write(ByteBuffer.wrap("abcdefgh".getBytes(StandardCharsets.UTF_8)));
                fc.truncate(5);
                ByteBuffer dst = ByteBuffer.allocate(5);
                fc.read(dst, 0);
                if (!"abcde".equals(new String(dst.array(), StandardCharsets.UTF_8))) throw new AssertionError("fc read");
            }
            if (!"abcde".equals(new String(Files.readAllBytes(p), StandardCharsets.UTF_8))) throw new AssertionError("Files.readAllBytes");
            checkVectorRanges(p);
            checkTransfers(p);
        } finally { Files.deleteIfExists(p); }
        System.out.println("API.STDLIB.NIO_FILE_CHANNEL passed");
    }
}
