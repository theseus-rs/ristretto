import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.NetworkInterface;
import java.net.StandardProtocolFamily;
import java.nio.ByteBuffer;
import java.nio.channels.DatagramChannel;
import java.nio.channels.NotYetConnectedException;
import support.Checks;

public class Test {
    private static void checkFamily(StandardProtocolFamily family, InetAddress loopback) throws Exception {
        try (DatagramChannel a = DatagramChannel.open(family);
             DatagramChannel b = DatagramChannel.open(family)) {
            a.bind(new InetSocketAddress(loopback, 0));
            b.bind(new InetSocketAddress(loopback, 0));
            b.configureBlocking(false);
            Checks.assertTrue(b.receive(ByteBuffer.allocate(2)) == null, "empty receive");
            Checks.assertThrows(NotYetConnectedException.class,
                    () -> b.write(ByteBuffer.wrap(new byte[]{9})), "write needs a peer");
            b.configureBlocking(true);
            ByteBuffer first = ByteBuffer.allocateDirect(6);
            first.put(new byte[]{1, 2, 3, 4, 5, 6}).flip();
            Checks.assertEquals(6, a.send(first, b.getLocalAddress()), "sent one packet");
            ByteBuffer small = ByteBuffer.allocate(3);
            Checks.assertTrue(a.getLocalAddress().equals(b.receive(small)), "sender address");
            Checks.assertEquals(3, small.position(), "short receive fills destination");
            Checks.assertEquals(3, (int) small.get(2), "packet prefix");

            java.net.SocketAddress bound = a.getLocalAddress();
            a.connect(b.getLocalAddress());
            b.connect(a.getLocalAddress());
            ByteBuffer[] outgoing = {ByteBuffer.wrap(new byte[]{10, 11}), ByteBuffer.wrap(new byte[]{12, 13, 14})};
            Checks.assertEquals(5L, b.write(outgoing), "gathered datagram");
            ByteBuffer head = ByteBuffer.allocateDirect(1);
            ByteBuffer tail = ByteBuffer.allocate(6);
            Checks.assertEquals(5L, a.read(new ByteBuffer[]{head, tail}), "scattered datagram");
            Checks.assertEquals(10, (int) head.get(0), "head byte");
            Checks.assertEquals(4, tail.position(), "tail length");
            Checks.assertEquals(14, (int) tail.get(3), "tail byte");
            a.disconnect();
            b.disconnect();
            Checks.assertFalse(a.isConnected(), "disconnect");
            b.configureBlocking(false);
            Checks.assertTrue(b.receive(ByteBuffer.allocate(8)) == null, "truncated remainder was discarded");
            // Modern DatagramChannel restores the specific bind address on disconnect.
            String version = System.getProperty("java.specification.version");
            if (!version.equals("1.8") && Integer.parseInt(version) >= 17) {
                Checks.assertTrue(bound.equals(a.getLocalAddress()), "restored bind address");
                Checks.assertEquals(1, b.send(ByteBuffer.wrap(new byte[]{42}), bound), "send after disconnect");
                ByteBuffer reply = ByteBuffer.allocate(1);
                Checks.assertTrue(b.getLocalAddress().equals(a.receive(reply)), "post-disconnect sender");
                Checks.assertEquals(42, (int) reply.get(0), "post-disconnect payload");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        checkFamily(StandardProtocolFamily.INET, InetAddress.getByName("127.0.0.1"));
        InetAddress v6 = InetAddress.getByName("::1");
        if (NetworkInterface.getByInetAddress(v6) != null) {
            checkFamily(StandardProtocolFamily.INET6, v6);
            System.out.println("IPv6 datagram channels passed");
        }
        System.out.println("datagram channels passed");
    }
}
