import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.AsynchronousFileChannel;
import java.nio.channels.AsynchronousServerSocketChannel;
import java.nio.channels.AsynchronousSocketChannel;
import java.nio.channels.CompletionHandler;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

public class Test {
    public static void main(String[] args) throws Exception {
        // 1. AsynchronousFileChannel write + read via Future
        Path tmp = Files.createTempFile("conformance-afc-", ".bin");
        try {
            byte[] msg = "async-file-channel-data".getBytes(StandardCharsets.UTF_8);
            try (AsynchronousFileChannel afc = AsynchronousFileChannel.open(
                    tmp, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
                int w = afc.write(ByteBuffer.wrap(msg), 0).get(10, TimeUnit.SECONDS).intValue();
                ByteBuffer readBuf = ByteBuffer.allocate(msg.length);
                int r = afc.read(readBuf, 0).get(10, TimeUnit.SECONDS).intValue();
                readBuf.flip();
                String got = new String(readBuf.array(), 0, r, StandardCharsets.UTF_8);
                System.out.println("AFC:" + w + "|" + r + "|" + got);
            }
        } finally {
            Files.deleteIfExists(tmp);
        }

        // 2. AsynchronousServerSocketChannel + AsynchronousSocketChannel loopback via CompletionHandler
        final CountDownLatch done = new CountDownLatch(1);
        final AtomicReference<String> received = new AtomicReference<String>("");
        final AtomicReference<Throwable> err = new AtomicReference<Throwable>();
        try (AsynchronousServerSocketChannel server = AsynchronousServerSocketChannel.open()) {
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            InetSocketAddress addr = (InetSocketAddress) server.getLocalAddress();

            server.accept(null, new CompletionHandler<AsynchronousSocketChannel, Void>() {
                @Override
                public void completed(final AsynchronousSocketChannel conn, Void att) {
                    final ByteBuffer buf = ByteBuffer.allocate(64);
                    conn.read(buf, null, new CompletionHandler<Integer, Void>() {
                        @Override
                        public void completed(Integer n, Void a) {
                            buf.flip();
                            received.set(new String(buf.array(), 0, n.intValue(), StandardCharsets.UTF_8));
                            try { conn.close(); } catch (Exception ignored) {}
                            done.countDown();
                        }
                        @Override
                        public void failed(Throwable exc, Void a) {
                            err.set(exc);
                            done.countDown();
                        }
                    });
                }
                @Override
                public void failed(Throwable exc, Void att) {
                    err.set(exc);
                    done.countDown();
                }
            });

            try (AsynchronousSocketChannel client = AsynchronousSocketChannel.open()) {
                client.connect(addr).get(10, TimeUnit.SECONDS);
                client.write(ByteBuffer.wrap("async-socket-ok".getBytes(StandardCharsets.UTF_8))).get(10, TimeUnit.SECONDS);
            }
            if (!done.await(10, TimeUnit.SECONDS)) {
                throw new AssertionError("async accept/read timed out");
            }
            if (err.get() != null) {
                throw new AssertionError(err.get());
            }
            System.out.println("ASC:" + received.get());
        }
    }
}
