import java.net.*;
import java.nio.charset.StandardCharsets;
public class Test {
    public static void main(String[] args) throws Exception {
        InetAddress lo = InetAddress.getByName("127.0.0.1");
        try (DatagramSocket rx = new DatagramSocket(0, lo); DatagramSocket tx = new DatagramSocket(0, lo)) {
            rx.setSoTimeout(3000);
            byte[] msg = "udp-ok".getBytes(StandardCharsets.UTF_8);
            tx.send(new DatagramPacket(msg, msg.length, lo, rx.getLocalPort()));
            byte[] buf = new byte[16];
            DatagramPacket pkt = new DatagramPacket(buf, buf.length);
            rx.receive(pkt);
            if (!"udp-ok".equals(new String(pkt.getData(), 0, pkt.getLength(), StandardCharsets.UTF_8))) {
                throw new AssertionError("udp payload");
            }
        }
        System.out.println("API.STDLIB.NET_LOOPBACK_UDP passed");
    }
}
