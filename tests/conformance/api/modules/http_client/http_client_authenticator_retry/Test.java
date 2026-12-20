import java.io.*;
import java.net.*;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.Base64;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    private static String readHeaders(InputStream in) throws IOException {
        ByteArrayOutputStream buf = new ByteArrayOutputStream();
        int p3 = 0, p2 = 0, p1 = 0, c;
        while ((c = in.read()) != -1) {
            buf.write(c);
            if (p3 == '\r' && p2 == '\n' && p1 == '\r' && c == '\n') break;
            p3 = p2; p2 = p1; p1 = c;
        }
        return buf.toString(StandardCharsets.ISO_8859_1);
    }

    public static void main(String[] args) throws Exception {
        String expectedAuth = "Basic " + Base64.getEncoder().encodeToString("alice:secret123".getBytes(StandardCharsets.UTF_8));
        AtomicInteger serverHits = new AtomicInteger();

        try (ServerSocket server = new ServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread srv = new Thread(() -> {
                for (int i = 0; i < 4; i++) {
                    try (Socket s = server.accept()) {
                        String hdrs = readHeaders(s.getInputStream());
                        String path = hdrs.split("\r\n")[0].split(" ")[1];
                        String authLine = null;
                        for (String line : hdrs.split("\r\n")) {
                            if (line.toLowerCase().startsWith("authorization:")) {
                                authLine = line.substring("authorization:".length()).trim();
                            }
                        }
                        serverHits.incrementAndGet();
                        OutputStream out = s.getOutputStream();
                        if (path.equals("/protected") && expectedAuth.equals(authLine)) {
                            String body = "welcome-alice";
                            String resp = "HTTP/1.1 200 OK\r\nContent-Length: " + body.length() + "\r\nConnection: close\r\n\r\n" + body;
                            out.write(resp.getBytes(StandardCharsets.ISO_8859_1));
                        } else {
                            String body = "denied";
                            String resp = "HTTP/1.1 401 Unauthorized\r\n"
                                    + "WWW-Authenticate: Basic realm=\"RistrettoRealm\"\r\n"
                                    + "Content-Length: " + body.length() + "\r\nConnection: close\r\n\r\n" + body;
                            out.write(resp.getBytes(StandardCharsets.ISO_8859_1));
                        }
                        out.flush();
                    } catch (IOException ignored) {
                    }
                }
            });
            srv.setDaemon(true);
            srv.start();

            AtomicInteger authCalls = new AtomicInteger();
            Authenticator auth = new Authenticator() {
                @Override
                protected PasswordAuthentication getPasswordAuthentication() {
                    authCalls.incrementAndGet();
                    return new PasswordAuthentication("alice", "secret123".toCharArray());
                }
            };

            HttpClient client = HttpClient.newBuilder()
                    .version(HttpClient.Version.HTTP_1_1)
                    .authenticator(auth)
                    .build();

            HttpResponse<String> ok = client.send(
                    HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/protected")).GET().build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("AUTH_OK:" + ok.statusCode() + ":" + ok.body() + ":CALLS=" + authCalls.get());

            // Client with no authenticator gets 401 directly
            HttpClient plain = HttpClient.newBuilder().version(HttpClient.Version.HTTP_1_1).build();
            HttpResponse<String> denied = plain.send(
                    HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/protected")).GET().build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("NO_AUTH:" + denied.statusCode() + ":" + denied.body());

            // Wake up remaining accept slot cleanly if needed
            try (Socket closePoke = new Socket("127.0.0.1", port)) {
                closePoke.getOutputStream().write("GET /done HTTP/1.1\r\nHost: localhost\r\n\r\n".getBytes(StandardCharsets.ISO_8859_1));
            } catch (IOException ignored) {}
            srv.join(5000);
        }
    }
}
