import java.io.InputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.channels.SocketChannel;
import support.Checks;

public class Test {
    static void check(boolean channel, boolean inline) throws Exception {
        try (ServerSocket listener = new ServerSocket(0, 1, InetAddress.getLoopbackAddress());
             Socket sender = channel ? SocketChannel.open().socket() : new Socket()) {
            sender.connect(new InetSocketAddress(listener.getInetAddress(), listener.getLocalPort()));
            try (Socket receiver = listener.accept()) {
                receiver.setSoTimeout(5000);
                Checks.assertFalse(receiver.getOOBInline(), "urgent data excluded by default");
                receiver.setOOBInline(inline);
                Checks.assertEquals(inline, receiver.getOOBInline(), "inline socket option");
                InputStream input = receiver.getInputStream();
                sender.getOutputStream().write(17);
                Checks.assertEquals(17, input.read(), "data before urgent byte");
                sender.sendUrgentData(0x119a);
                sender.getOutputStream().write(31);
                if (inline) {
                    Checks.assertEquals(0x9a, input.read(), "only the low eight bits are urgent");
                }
                Checks.assertEquals(31, input.read(), "data after urgent byte");
                sender.shutdownOutput();
                Checks.assertEquals(-1, input.read(), "end of stream");
            }
        }
    }

    public static void main(String[] args) throws Exception {
        for (boolean channel : new boolean[]{false, true}) {
            check(channel, false);
            check(channel, true);
        }
        System.out.println("socket urgent data passed");
    }
}
