import com.sun.net.httpserver.HttpServer;
import java.io.OutputStream;
import java.net.CookieManager;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.stream.Collectors;

public class Test {
    public static void main(String[] args) throws Exception {
        HttpServer server = HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
        server.createContext("/lines", ex -> {
            String custom = ex.getRequestHeaders().getFirst("X-Client-Tag");
            ex.getResponseHeaders().add("Set-Cookie", "session=s1; Path=/");
            byte[] body = ("line1:" + custom + "\nline2:ok\n").getBytes(StandardCharsets.UTF_8);
            ex.sendResponseHeaders(200, body.length);
            try (OutputStream os = ex.getResponseBody()) {
                os.write(body);
            }
        });
        server.createContext("/check-cookie", ex -> {
            String cookie = ex.getRequestHeaders().getFirst("Cookie");
            byte[] body = ("COOKIE=" + cookie).getBytes(StandardCharsets.UTF_8);
            ex.sendResponseHeaders(200, body.length);
            try (OutputStream os = ex.getResponseBody()) {
                os.write(body);
            }
        });
        server.start();
        try {
            int port = server.getAddress().getPort();
            CookieManager cm = new CookieManager();
            HttpClient client = HttpClient.newBuilder()
                    .cookieHandler(cm)
                    .version(HttpClient.Version.HTTP_1_1)
                    .build();

            HttpRequest req1 = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/lines"))
                    .header("X-Client-Tag", "conformance")
                    .GET()
                    .build();
            HttpResponse<java.util.stream.Stream<String>> resp1 = client.send(req1, HttpResponse.BodyHandlers.ofLines());
            List<String> lines = resp1.body().collect(Collectors.toList());
            System.out.println("LINES:" + resp1.statusCode() + "|" + lines);

            HttpRequest req2 = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/check-cookie"))
                    .GET()
                    .build();
            HttpResponse<String> resp2 = client.send(req2, HttpResponse.BodyHandlers.ofString());
            System.out.println("COOKIE_RESP:" + resp2.body());
        } finally {
            server.stop(0);
        }
    }
}
