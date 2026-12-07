import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.SocketAddress;
import java.nio.ByteBuffer;
import java.nio.channels.DatagramChannel;
import java.nio.charset.StandardCharsets;

public class Test {
    public static void main(String[] args) throws Exception {
        InetAddress lo = InetAddress.getLoopbackAddress();
        try (DatagramChannel server1 = DatagramChannel.open();
             DatagramChannel server2 = DatagramChannel.open();
             DatagramChannel client = DatagramChannel.open()) {
            server1.bind(new InetSocketAddress(lo, 0));
            server2.bind(new InetSocketAddress(lo, 0));
            client.bind(new InetSocketAddress(lo, 0));

            SocketAddress addr1 = server1.getLocalAddress();
            SocketAddress addr2 = server2.getLocalAddress();

            client.connect(addr1);
            boolean connBefore = client.isConnected();
            client.write(ByteBuffer.wrap("ONE".getBytes(StandardCharsets.UTF_8)));
            ByteBuffer r1 = ByteBuffer.allocate(16);
            server1.receive(r1);
            r1.flip();
            String s1 = StandardCharsets.UTF_8.decode(r1).toString();

            client.disconnect();
            boolean connAfter = client.isConnected();
            boolean remoteNull = client.getRemoteAddress() == null;

            client.send(ByteBuffer.wrap("TWO".getBytes(StandardCharsets.UTF_8)), addr2);
            ByteBuffer r2 = ByteBuffer.allocate(16);
            server2.receive(r2);
            r2.flip();
            String s2 = StandardCharsets.UTF_8.decode(r2).toString();

            System.out.println("CONN:" + connBefore + "->" + connAfter + "|REM_NULL:" + remoteNull + "|MSG:" + s1 + "," + s2);
        }
    }
}
