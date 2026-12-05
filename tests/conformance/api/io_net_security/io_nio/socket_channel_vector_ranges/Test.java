import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        try (ServerSocketChannel server = ServerSocketChannel.open()) {
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            try (SocketChannel writer = SocketChannel.open(server.getLocalAddress());
                 SocketChannel reader = server.accept()) {
                ByteBuffer skipped = ByteBuffer.wrap(new byte[]{99});
                ByteBuffer head = ByteBuffer.allocateDirect(4);
                head.put(new byte[]{0, 11, 12, 0});
                head.position(1);
                head.limit(3);
                ByteBuffer tail = ByteBuffer.wrap(new byte[]{13, 14}).asReadOnlyBuffer();
                ByteBuffer[] src = {skipped, head, ByteBuffer.allocate(0), tail, skipped};
                ByteBuffer first = ByteBuffer.wrap(new byte[]{55, 55, 55});
                first.position(1);
                ByteBuffer last = ByteBuffer.allocateDirect(4);
                ByteBuffer[] dst = {skipped, first, ByteBuffer.allocate(0), last, skipped};
                reader.configureBlocking(false);
                Checks.assertEquals(0L, reader.read(dst, 1, 3), "empty nonblocking scatter");
                Checks.assertEquals(1, first.position(), "empty read preserves position");
                reader.configureBlocking(true);
                Checks.assertEquals(0L, writer.write(src, 2, 1), "empty gather");
                while (head.hasRemaining() || tail.hasRemaining()) {
                    writer.write(src, 1, 3);
                }
                writer.shutdownOutput();
                long count = 0;
                long read;
                while ((read = reader.read(dst, 1, 3)) != -1) {
                    count += read;
                }
                Checks.assertEquals(4L, count, "bytes before peer EOF");
                Checks.assertEquals(3, first.position(), "first destination filled");
                Checks.assertEquals(2, last.position(), "last destination partly filled");
                Checks.assertEquals(55, (int) first.get(0), "preserved prefix");
                Checks.assertEquals(11, (int) first.get(1), "first byte");
                Checks.assertEquals(12, (int) first.get(2), "second byte");
                Checks.assertEquals(13, (int) last.get(0), "third byte");
                Checks.assertEquals(14, (int) last.get(1), "fourth byte");
                Checks.assertEquals(0, skipped.position(), "buffers outside the range untouched");
            }
        }
        System.out.println("socket channel vector ranges passed");
    }
}
