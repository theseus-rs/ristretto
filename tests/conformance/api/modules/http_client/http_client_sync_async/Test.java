import java.io.*;
import java.net.*;
import java.net.http.*;
import java.nio.charset.StandardCharsets;
import java.time.Duration;
import java.util.concurrent.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        try (ServerSocket server = new ServerSocket(0, 10, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread serverThread = new Thread(() -> {
                for (int i = 0; i < 2; i++) {
                    try (Socket s = server.accept()) {
                        s.setSoTimeout(30000);
                        BufferedReader br = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.US_ASCII));
                        String reqLine = br.readLine();
                        int contentLen = 0;
                        String line;
                        while ((line = br.readLine()) != null && !line.isEmpty()) {
                            if (line.toLowerCase(java.util.Locale.ROOT).startsWith("content-length:")) {
                                contentLen = Integer.parseInt(line.substring("content-length:".length()).trim());
                            }
                        }
                        char[] bodyChars = new char[contentLen];
                        int read = 0;
                        while (read < contentLen) {
                            int n = br.read(bodyChars, read, contentLen - read);
                            if (n == -1) break;
                            read += n;
                        }
                        String respBody = reqLine.startsWith("POST")
                            ? "ECHO:" + new String(bodyChars, 0, read)
                            : "GET-OK";
                        byte[] respBytes = respBody.getBytes(StandardCharsets.UTF_8);
                        OutputStream out = s.getOutputStream();
                        String hdr = "HTTP/1.1 200 OK\r\n"
                                   + "X-Conformance: yes\r\n"
                                   + "Content-Length: " + respBytes.length + "\r\n"
                                   + "Connection: close\r\n\r\n";
                        out.write(hdr.getBytes(StandardCharsets.US_ASCII));
                        out.write(respBytes);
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
                .connectTimeout(Duration.ofSeconds(30))
                .build();

            // Sync GET
            HttpRequest getReq = HttpRequest.newBuilder()
                .uri(URI.create("http://127.0.0.1:" + port + "/hello"))
                .timeout(Duration.ofSeconds(30))
                .GET()
                .build();
            HttpResponse<String> getResp = client.send(getReq, HttpResponse.BodyHandlers.ofString());
            Checks.assertEquals(getResp.statusCode(), 200, "GET status");
            Checks.assertEquals(getResp.body(), "GET-OK", "GET body");
            Checks.assertEquals(getResp.headers().firstValue("X-Conformance").orElse(""), "yes", "GET header");

            // Async POST
            HttpRequest postReq = HttpRequest.newBuilder()
                .uri(URI.create("http://127.0.0.1:" + port + "/echo"))
                .timeout(Duration.ofSeconds(30))
                .POST(HttpRequest.BodyPublishers.ofString("payload-42"))
                .build();
            HttpResponse<String> postResp = client.sendAsync(postReq, HttpResponse.BodyHandlers.ofString())
                .get(30, TimeUnit.SECONDS);
            Checks.assertEquals(postResp.statusCode(), 200, "POST status");
            Checks.assertEquals(postResp.body(), "ECHO:payload-42", "POST body");

            serverThread.join(10000);
        }
        System.out.println("API.MODULES.HTTP_CLIENT_SYNC_ASYNC passed");
    }
}
