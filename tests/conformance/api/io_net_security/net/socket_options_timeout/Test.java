import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        try (ServerSocket server = new ServerSocket()) {
            server.setReuseAddress(true);
            server.bind(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0));
            server.setSoTimeout(50);
            Checks.assertThrows(SocketTimeoutException.class, server::accept, "ServerSocket SO_TIMEOUT");
            server.setSoTimeout(5000);

            int port = server.getLocalPort();
            Thread srv = new Thread(() -> {
                try (Socket s = server.accept()) {
                    s.setTcpNoDelay(true);
                    Checks.assertTrue(s.getTcpNoDelay(), "TCP_NODELAY");
                    byte[] req = Checks.readAllBytes(s.getInputStream());
                    OutputStream out = s.getOutputStream();
                    out.write(("ACK:" + new String(req, StandardCharsets.US_ASCII)).getBytes(StandardCharsets.US_ASCII));
                    out.flush();
                    s.shutdownOutput();
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            srv.start();

            try (Socket client = new Socket(InetAddress.getLoopbackAddress(), port)) {
                for (boolean enabled : new boolean[]{true, false}) {
                    client.setKeepAlive(enabled);
                    client.setTcpNoDelay(enabled);
                    client.setReuseAddress(enabled);
                    Checks.assertEquals(enabled, client.getKeepAlive(), "keep-alive option");
                    Checks.assertEquals(enabled, client.getTcpNoDelay(), "no-delay option");
                    Checks.assertEquals(enabled, client.getReuseAddress(), "reuse-address option");
                }
                client.setTcpNoDelay(true);
                client.setSoTimeout(5000);
                client.getOutputStream().write("PING".getBytes(StandardCharsets.US_ASCII));
                client.shutdownOutput(); // half-close signals EOF to server while keeping input open!
                String reply = new String(Checks.readAllBytes(client.getInputStream()), StandardCharsets.US_ASCII);
                Checks.assertEquals(reply, "ACK:PING", "half-close round-trip");
            }
            srv.join(5000);
        }
        System.out.println("API.NET.SOCKET_OPTIONS_TIMEOUT passed");
    }
}
