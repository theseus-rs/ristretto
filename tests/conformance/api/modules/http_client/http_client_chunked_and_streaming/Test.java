import java.io.*;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.List;

public class Test {
    private static String readHeaders(InputStream in) throws IOException {
        ByteArrayOutputStream buf = new ByteArrayOutputStream();
        int prev3 = 0, prev2 = 0, prev1 = 0, cur;
        while ((cur = in.read()) != -1) {
            buf.write(cur);
            if (prev3 == '\r' && prev2 == '\n' && prev1 == '\r' && cur == '\n') {
                break;
            }
            prev3 = prev2;
            prev2 = prev1;
            prev1 = cur;
        }
        return buf.toString(StandardCharsets.ISO_8859_1);
    }

    private static byte[] readChunkedBody(InputStream in) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        while (true) {
            StringBuilder line = new StringBuilder();
            int b;
            while ((b = in.read()) != -1) {
                if (b == '\r') {
                    in.read(); // \n
                    break;
                }
                line.append((char) b);
            }
            int size = Integer.parseInt(line.toString().trim(), 16);
            if (size == 0) {
                // consume trailing CRLF
                in.read();
                in.read();
                break;
            }
            byte[] chunk = in.readNBytes(size);
            out.write(chunk);
            in.read(); // \r
            in.read(); // \n
        }
        return out.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        try (ServerSocket server = new ServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread srv = new Thread(() -> {
                for (int reqIdx = 0; reqIdx < 3; reqIdx++) {
                    try (Socket s = server.accept()) {
                        InputStream in = s.getInputStream();
                        OutputStream out = s.getOutputStream();
                        String hdrs = readHeaders(in);
                        String firstLine = hdrs.split("\r\n")[0];
                        if (firstLine.startsWith("GET /chunked ")) {
                            String resp = "HTTP/1.1 200 OK\r\n"
                                    + "Transfer-Encoding: chunked\r\n"
                                    + "Content-Type: text/plain\r\n"
                                    + "Connection: close\r\n\r\n"
                                    + "5\r\nHello\r\n"
                                    + "1\r\n-\r\n"
                                    + "7\r\nChunked\r\n"
                                    + "0\r\n\r\n";
                            out.write(resp.getBytes(StandardCharsets.ISO_8859_1));
                            out.flush();
                        } else if (firstLine.startsWith("POST /stream ")) {
                            int contentLength = -1;
                            for (String line : hdrs.split("\r\n")) {
                                if (line.toLowerCase().startsWith("content-length:")) {
                                    contentLength = Integer.parseInt(line.substring("content-length:".length()).trim());
                                }
                            }
                            byte[] body = contentLength >= 0 ? in.readNBytes(contentLength) : readChunkedBody(in);
                            String reply = "LEN=" + body.length + ":" + new String(body, StandardCharsets.UTF_8);
                            byte[] rBytes = reply.getBytes(StandardCharsets.UTF_8);
                            String resp = "HTTP/1.1 200 OK\r\n"
                                    + "Content-Length: " + rBytes.length + "\r\n"
                                    + "Connection: close\r\n\r\n";
                            out.write(resp.getBytes(StandardCharsets.ISO_8859_1));
                            out.write(rBytes);
                            out.flush();
                        } else {
                            String body = "discard-me-payload";
                            String resp = "HTTP/1.1 200 OK\r\n"
                                    + "Content-Length: " + body.length() + "\r\n"
                                    + "Connection: close\r\n\r\n" + body;
                            out.write(resp.getBytes(StandardCharsets.ISO_8859_1));
                            out.flush();
                        }
                    } catch (IOException ignored) {
                    }
                }
            });
            srv.setDaemon(true);
            srv.start();

            HttpClient client = HttpClient.newBuilder()
                    .version(HttpClient.Version.HTTP_1_1)
                    .build();

            // 1. Chunked response -> BodyHandlers.ofByteArray
            HttpRequest r1 = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/chunked")).GET().build();
            HttpResponse<byte[]> resp1 = client.send(r1, HttpResponse.BodyHandlers.ofByteArray());
            System.out.println("CHUNKED:" + resp1.statusCode() + ":" + new String(resp1.body(), StandardCharsets.UTF_8));

            // 2. Streaming request body (ofByteArrays) -> BodyHandlers.ofInputStream
            List<byte[]> parts = Arrays.asList(
                    "alpha-".getBytes(StandardCharsets.UTF_8),
                    "beta-".getBytes(StandardCharsets.UTF_8),
                    "gamma".getBytes(StandardCharsets.UTF_8));
            HttpRequest r2 = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/stream"))
                    .POST(HttpRequest.BodyPublishers.ofByteArrays(parts))
                    .build();
            HttpResponse<InputStream> resp2 = client.send(r2, HttpResponse.BodyHandlers.ofInputStream());
            String body2 = new String(resp2.body().readAllBytes(), StandardCharsets.UTF_8);
            System.out.println("STREAM_ECHO:" + resp2.statusCode() + ":" + body2);

            // 3. BodyHandlers.discarding
            HttpRequest r3 = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/discard")).GET().build();
            HttpResponse<Void> resp3 = client.send(r3, HttpResponse.BodyHandlers.discarding());
            System.out.println("DISCARD:" + resp3.statusCode() + ":" + (resp3.body() == null));

            srv.join(5000);
        }
    }
}
