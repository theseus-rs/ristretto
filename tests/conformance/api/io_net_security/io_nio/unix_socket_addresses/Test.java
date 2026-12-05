import java.io.IOException;
import java.net.StandardProtocolFamily;
import java.net.UnixDomainSocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import java.nio.file.Files;
import java.nio.file.Path;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        Path shortRoot = Path.of("/tmp");
        Path directory = Files.isDirectory(shortRoot) ? Files.createTempDirectory(shortRoot, "uds")
                : Files.createTempDirectory("uds");
        Path path = directory.resolve("server");
        UnixDomainSocketAddress address = UnixDomainSocketAddress.of(path);
        try (ServerSocketChannel server = ServerSocketChannel.open(StandardProtocolFamily.UNIX)) {
            server.configureBlocking(false);
            server.bind(address);
            Checks.assertTrue(server.accept() == null, "empty nonblocking accept");
            try (SocketChannel client = SocketChannel.open(StandardProtocolFamily.UNIX)) {
                client.configureBlocking(false);
                if (!client.connect(address)) {
                    long start = System.nanoTime();
                    while (!client.finishConnect()) {
                        if (System.nanoTime() - start > 5_000_000_000L) throw new AssertionError("connect timed out");
                        Thread.sleep(10);
                    }
                }
                server.configureBlocking(true);
                client.configureBlocking(true);
                try (SocketChannel peer = server.accept()) {
                    Checks.assertEquals(address, peer.getLocalAddress(), "accepted local pathname");
                    Checks.assertEquals(address, client.getRemoteAddress(), "connected remote pathname");
                    Checks.assertEquals(UnixDomainSocketAddress.of(""), client.getLocalAddress(), "unnamed client");
                    Checks.assertEquals(client.getLocalAddress(), peer.getRemoteAddress(), "unnamed peer");
                    ByteBuffer payload = ByteBuffer.wrap(new byte[]{11, 22});
                    while (payload.hasRemaining()) client.write(payload);
                    client.shutdownOutput();
                    ByteBuffer received = ByteBuffer.allocate(3);
                    while (peer.read(received) != -1) { }
                    Checks.assertEquals(2, received.position(), "data before half close");
                    Checks.assertEquals(22, (int) received.get(1), "last byte");
                }
            }
            try (SocketChannel client = SocketChannel.open(StandardProtocolFamily.UNIX)) {
                UnixDomainSocketAddress absent = UnixDomainSocketAddress.of(directory.resolve("absent"));
                Checks.assertThrows(IOException.class, () -> client.connect(absent), "missing socket file");
                Checks.assertTrue(!client.isOpen(), "failed connect closes channel");
            }
        } finally {
            Files.deleteIfExists(path);
            Files.deleteIfExists(directory);
        }
        System.out.println("Unix socket address and close checks passed");
    }
}
