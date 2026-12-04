import java.net.*;
import java.nio.*;
import java.nio.channels.*;
import java.nio.charset.StandardCharsets;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // Non-blocking ServerSocketChannel + SocketChannel + Selector loopback echo
        try (Selector selector = Selector.open();
             ServerSocketChannel server = ServerSocketChannel.open()) {
            server.configureBlocking(false);
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            int port = ((InetSocketAddress) server.getLocalAddress()).getPort();
            server.register(selector, SelectionKey.OP_ACCEPT);

            final String[] clientReply = new String[1];
            Thread client = new Thread(() -> {
                try (SocketChannel sc = SocketChannel.open(new InetSocketAddress(InetAddress.getLoopbackAddress(), port))) {
                    // Gathering write
                    ByteBuffer[] bufs = new ByteBuffer[]{
                        ByteBuffer.wrap("Hello ".getBytes(StandardCharsets.US_ASCII)),
                        ByteBuffer.wrap("NIO!".getBytes(StandardCharsets.US_ASCII))
                    };
                    while (bufs[0].hasRemaining() || bufs[1].hasRemaining()) {
                        sc.write(bufs);
                    }
                    sc.shutdownOutput();
                    ByteBuffer in = ByteBuffer.allocate(64);
                    while (sc.read(in) != -1) {}
                    in.flip();
                    byte[] out = new byte[in.remaining()];
                    in.get(out);
                    clientReply[0] = new String(out, StandardCharsets.US_ASCII);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            client.start();

            boolean done = false;
            ByteBuffer buf = ByteBuffer.allocate(64);
            while (!done) {
                selector.select(5000);
                java.util.Iterator<SelectionKey> it = selector.selectedKeys().iterator();
                while (it.hasNext()) {
                    SelectionKey key = it.next();
                    it.remove();
                    if (key.isAcceptable()) {
                        SocketChannel accepted = server.accept();
                        accepted.configureBlocking(false);
                        accepted.register(selector, SelectionKey.OP_READ);
                    } else if (key.isReadable()) {
                        SocketChannel ch = (SocketChannel) key.channel();
                        int n = ch.read(buf);
                        if (n == -1) {
                            buf.flip();
                            while (buf.hasRemaining()) ch.write(buf);
                            ch.close();
                            done = true;
                        }
                    }
                }
            }
            client.join(5000);
            Checks.assertEquals(clientReply[0], "Hello NIO!", "Selector echo payload");
        }

        // Pipe channel
        Pipe pipe = Pipe.open();
        try (Pipe.SinkChannel sink = pipe.sink(); Pipe.SourceChannel source = pipe.source()) {
            sink.write(ByteBuffer.wrap("pipe-msg".getBytes(StandardCharsets.US_ASCII)));
            ByteBuffer readBuf = ByteBuffer.allocate(16);
            int n = source.read(readBuf);
            Checks.assertEquals(n, 8, "Pipe read bytes");
            readBuf.flip();
            byte[] arr = new byte[n];
            readBuf.get(arr);
            Checks.assertEquals(new String(arr, StandardCharsets.US_ASCII), "pipe-msg", "Pipe content");
        }

        System.out.println("API.IONIO.SELECTOR_CHANNELS passed");
    }
}
