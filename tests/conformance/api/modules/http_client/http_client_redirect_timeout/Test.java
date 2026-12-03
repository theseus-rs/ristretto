import java.io.*;
import java.net.*;
import java.net.http.*;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        // 1) Redirect.NORMAL follows 302 -> 200
        try (ServerSocket server = new ServerSocket(0, 10, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread serverThread = new Thread(() -> {
                for (int i = 0; i < 2; i++) {
                    try (Socket s = server.accept()) {
                        BufferedReader br = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.US_ASCII));
                        String reqLine = br.readLine();
                        String line;
                        while ((line = br.readLine()) != null && !line.isEmpty()) {}
                        OutputStream out = s.getOutputStream();
                        if (reqLine != null && reqLine.contains("/old")) {
                            String hdr = "HTTP/1.1 302 Found\r\n"
                                       + "Location: /new\r\n"
                                       + "Content-Length: 0\r\n"
                                       + "Connection: close\r\n\r\n";
                            out.write(hdr.getBytes(StandardCharsets.US_ASCII));
                        } else {
                            byte[] body = "REDIRECTED-OK".getBytes(StandardCharsets.UTF_8);
                            String hdr = "HTTP/1.1 200 OK\r\n"
                                       + "Content-Length: " + body.length + "\r\n"
                                       + "Connection: close\r\n\r\n";
                            out.write(hdr.getBytes(StandardCharsets.US_ASCII));
                            out.write(body);
                        }
                        out.flush();
                    } catch (Exception e) {
                        return;
                    }
                }
            });
            serverThread.setDaemon(true);
            serverThread.start();

            HttpClient client = HttpClient.newBuilder()
                .version(HttpClient.Version.HTTP_1_1)
                .followRedirects(HttpClient.Redirect.NORMAL)
                .build();
            HttpRequest req = HttpRequest.newBuilder()
                .uri(URI.create("http://127.0.0.1:" + port + "/old"))
                .GET()
                .build();
            HttpResponse<String> resp = client.send(req, HttpResponse.BodyHandlers.ofString());
            Checks.assertEquals(resp.statusCode(), 200, "redirect final status");
            Checks.assertEquals(resp.body(), "REDIRECTED-OK", "redirect final body");
            Checks.assertTrue(resp.uri().getPath().equals("/new"), "final URI path");
            serverThread.join(3000);
        }

        // 2) Request timeout raises HttpTimeoutException
        try (ServerSocket slowServer = new ServerSocket(0, 10, InetAddress.getLoopbackAddress())) {
            int port = slowServer.getLocalPort();
            Thread slowThread = new Thread(() -> {
                try (Socket s = slowServer.accept()) {
                    Thread.sleep(2000);
                } catch (Exception ignored) {}
            });
            slowThread.setDaemon(true);
            slowThread.start();

            HttpClient client = HttpClient.newBuilder()
                .version(HttpClient.Version.HTTP_1_1)
                .build();
            HttpRequest req = HttpRequest.newBuilder()
                .uri(URI.create("http://127.0.0.1:" + port + "/slow"))
                .timeout(Duration.ofMillis(250))
                .GET()
                .build();
            Checks.assertThrows(HttpTimeoutException.class,
                () -> client.send(req, HttpResponse.BodyHandlers.ofString()),
                "request timeout throws HttpTimeoutException");
        }

        System.out.println("API.MODULES.HTTP_CLIENT_REDIRECT_TIMEOUT passed");
    }
}
