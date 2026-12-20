import java.io.*;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.List;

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

    private static int contentLength(String headers) {
        for (String line : headers.split("\r\n")) {
            if (line.toLowerCase().startsWith("content-length:")) {
                return Integer.parseInt(line.substring("content-length:".length()).trim());
            }
        }
        return 0;
    }

    public static void main(String[] args) throws Exception {
        // Request builder validation
        try {
            HttpRequest.newBuilder(URI.create("http://127.0.0.1/")).header("Host", "evil.example").build();
            System.out.println("FORBIDDEN_HDR:OK");
        } catch (IllegalArgumentException e) {
            System.out.println("FORBIDDEN_HDR:IAE");
        }
        try {
            HttpRequest.newBuilder(URI.create("ftp://127.0.0.1/")).build();
            System.out.println("BAD_SCHEME:OK");
        } catch (IllegalArgumentException e) {
            System.out.println("BAD_SCHEME:IAE");
        }

        try (ServerSocket server = new ServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread srv = new Thread(() -> {
                for (int i = 0; i < 6; i++) {
                    try (Socket s = server.accept()) {
                        InputStream in = s.getInputStream();
                        OutputStream out = s.getOutputStream();
                        String hdrs = readHeaders(in);
                        int cl = contentLength(hdrs);
                        byte[] reqBody = cl > 0 ? in.readNBytes(cl) : new byte[0];
                        String reqLine = hdrs.split("\r\n")[0];
                        String method = reqLine.split(" ")[0];
                        String path = reqLine.split(" ")[1];

                        String status = "200 OK";
                        String body = method + ":" + new String(reqBody, StandardCharsets.UTF_8);
                        if (path.equals("/missing")) {
                            status = "404 Not Found";
                            body = "not-here";
                        } else if (path.equals("/boom")) {
                            status = "500 Internal Server Error";
                            body = "server-err";
                        } else if (method.equals("DELETE")) {
                            status = "204 No Content";
                            body = "";
                        } else if (method.equals("HEAD")) {
                            status = "200 OK";
                            body = "";
                        }
                        byte[] b = body.getBytes(StandardCharsets.UTF_8);
                        StringBuilder resp = new StringBuilder();
                        resp.append("HTTP/1.1 ").append(status).append("\r\n");
                        resp.append("X-Multi: first\r\n");
                        resp.append("X-Multi: second\r\n");
                        resp.append("X-Num: 42\r\n");
                        if (!status.startsWith("204")) {
                            resp.append("Content-Length: ").append(method.equals("HEAD") ? 1234 : b.length).append("\r\n");
                        }
                        resp.append("Connection: close\r\n\r\n");
                        out.write(resp.toString().getBytes(StandardCharsets.ISO_8859_1));
                        if (!method.equals("HEAD") && b.length > 0) {
                            out.write(b);
                        }
                        out.flush();
                    } catch (IOException ignored) {
                    }
                }
            });
            srv.setDaemon(true);
            srv.start();

            HttpClient client = HttpClient.newBuilder().version(HttpClient.Version.HTTP_1_1).build();
            String base = "http://127.0.0.1:" + port;

            HttpResponse<String> rPut = client.send(
                    HttpRequest.newBuilder(URI.create(base + "/item")).PUT(HttpRequest.BodyPublishers.ofString("put-val")).build(),
                    HttpResponse.BodyHandlers.ofString());
            List<String> multi = rPut.headers().allValues("x-multi");
            System.out.println("PUT:" + rPut.statusCode() + ":" + rPut.body()
                    + "|MULTI=" + multi + "|NUM=" + rPut.headers().firstValueAsLong("X-NUM").orElse(-1));

            HttpResponse<String> rPatch = client.send(
                    HttpRequest.newBuilder(URI.create(base + "/item")).method("PATCH", HttpRequest.BodyPublishers.ofString("patch-val")).build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("PATCH:" + rPatch.statusCode() + ":" + rPatch.body());

            HttpResponse<String> rDel = client.send(
                    HttpRequest.newBuilder(URI.create(base + "/item")).DELETE().build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("DELETE:" + rDel.statusCode() + ":EMPTY=" + rDel.body().isEmpty());

            HttpResponse<String> rHead = client.send(
                    HttpRequest.newBuilder(URI.create(base + "/item")).method("HEAD", HttpRequest.BodyPublishers.noBody()).build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("HEAD:" + rHead.statusCode() + ":CL=" + rHead.headers().firstValueAsLong("content-length").orElse(-1) + ":EMPTY=" + rHead.body().isEmpty());

            HttpResponse<String> r404 = client.send(
                    HttpRequest.newBuilder(URI.create(base + "/missing")).GET().build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("S404:" + r404.statusCode() + ":" + r404.body());

            HttpResponse<String> r500 = client.send(
                    HttpRequest.newBuilder(URI.create(base + "/boom")).GET().build(),
                    HttpResponse.BodyHandlers.ofString());
            System.out.println("S500:" + r500.statusCode() + ":" + r500.body());

            srv.join(5000);
        }
    }
}
