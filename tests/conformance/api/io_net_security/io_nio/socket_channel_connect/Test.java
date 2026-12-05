import java.net.ConnectException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.NetworkInterface;
import java.nio.ByteBuffer;
import java.nio.channels.AlreadyConnectedException;
import java.nio.channels.NoConnectionPendingException;
import java.nio.channels.SelectionKey;
import java.nio.channels.Selector;
import java.nio.channels.ServerSocketChannel;
import java.nio.channels.SocketChannel;
import support.Checks;

public class Test {
    static void connect(SocketChannel client, InetSocketAddress address) throws Exception {
        client.configureBlocking(false);
        if (client.connect(address)) return;
        Checks.assertTrue(client.isConnectionPending(), "pending connect");
        try (Selector selector = Selector.open()) {
            SelectionKey key = client.register(selector, SelectionKey.OP_CONNECT);
            long start = System.nanoTime();
            while (System.nanoTime() - start < 5_000_000_000L) {
                selector.select(100);
                if (selector.selectedKeys().remove(key)) {
                    Checks.assertTrue(key.isConnectable(), "connect readiness");
                    if (client.finishConnect()) return;
                }
            }
            throw new AssertionError("connect did not complete");
        }
    }

    private static void checkLoopback(InetAddress ip) throws Exception {
        try (ServerSocketChannel server = ServerSocketChannel.open();
             SocketChannel client = SocketChannel.open()) {
            server.bind(new InetSocketAddress(ip, 0));
            server.configureBlocking(false);
            Checks.assertTrue(server.accept() == null, "no pending accept");
            InetSocketAddress target = (InetSocketAddress) server.getLocalAddress();
            Checks.assertThrows(NoConnectionPendingException.class, () -> client.finishConnect(), "unconnected");
            connect(client, target);
            Checks.assertTrue(client.isConnected() && !client.isConnectionPending(), "connected");
            Checks.assertTrue(client.finishConnect(), "already finished");
            Checks.assertThrows(AlreadyConnectedException.class, () -> client.connect(target), "duplicate connect");
            server.configureBlocking(true);
            try (SocketChannel peer = server.accept()) {
                Checks.assertTrue(peer.getRemoteAddress().equals(client.getLocalAddress()), "client address");
                Checks.assertTrue(target.equals(client.getRemoteAddress()), "server address");
                client.configureBlocking(true);
                client.write(ByteBuffer.wrap(new byte[] {19}));
                client.shutdownOutput();
                ByteBuffer received = ByteBuffer.allocate(2);
                Checks.assertEquals(1, peer.read(received), "queued byte");
                Checks.assertEquals(19, received.get(0), "payload");
                Checks.assertEquals(-1, peer.read(received), "EOF after half-close");
            }
        }
        InetSocketAddress closedPort;
        try (ServerSocketChannel listener = ServerSocketChannel.open()) {
            listener.bind(new InetSocketAddress(ip, 0));
            closedPort = (InetSocketAddress) listener.getLocalAddress();
        }
        try (SocketChannel failed = SocketChannel.open()) {
            Checks.assertThrows(ConnectException.class, () -> failed.connect(closedPort), "connection refused");
            Checks.assertFalse(failed.isOpen(), "failed connect closes the channel");
        }
        try (SocketChannel failed = SocketChannel.open()) {
            Checks.assertThrows(ConnectException.class, () -> connect(failed, closedPort), "asynchronous refusal");
            Checks.assertFalse(failed.isOpen(), "failed finishConnect closes the channel");
        }
    }

    public static void main(String[] args) throws Exception {
        checkLoopback(InetAddress.getByName("127.0.0.1"));
        InetAddress v6 = InetAddress.getByName("::1");
        if (NetworkInterface.getByInetAddress(v6) != null) {
            checkLoopback(v6);
            System.out.println("IPv6 socket channel connect passed");
        }
        System.out.println("socket channel connect passed");
    }
}
