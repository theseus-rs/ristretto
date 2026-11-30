import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
public class Test {
    public static void main(String[] args) throws Exception {
        final ServerSocket ss = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"));
        final int port = ss.getLocalPort();
        Thread srv = new Thread(new Runnable() {
            public void run() {
                try (Socket s = ss.accept()) {
                    byte[] b = new byte[4];
                    if (s.getInputStream().read(b) == 4) s.getOutputStream().write(b);
                } catch (IOException ignored) {}
            }
        });
        srv.start();
        try (Socket cli = new Socket("127.0.0.1", port)) {
            cli.getOutputStream().write("ping".getBytes(StandardCharsets.UTF_8));
            byte[] r = new byte[4];
            int n = cli.getInputStream().read(r);
            if (n != 4 || !"ping".equals(new String(r, StandardCharsets.UTF_8))) throw new AssertionError("echo");
        } finally { ss.close(); srv.join(); }
        System.out.println("API.STDLIB.NET_LOOPBACK_TCP passed");
    }
}
