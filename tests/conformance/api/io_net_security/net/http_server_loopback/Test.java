import com.sun.net.httpserver.Filter;
import com.sun.net.httpserver.HttpContext;
import com.sun.net.httpserver.HttpExchange;
import com.sun.net.httpserver.HttpHandler;
import com.sun.net.httpserver.HttpServer;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.URL;
import java.nio.charset.StandardCharsets;

public class Test {
    private static String readAll(InputStream in) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[256];
        int n;
        while ((n = in.read(buf)) != -1) {
            out.write(buf, 0, n);
        }
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    public static void main(String[] args) throws Exception {
        HttpServer server = HttpServer.create(new InetSocketAddress(InetAddress.getLoopbackAddress(), 0), 0);
        HttpContext ctx = server.createContext("/echo", new HttpHandler() {
            @Override
            public void handle(HttpExchange ex) throws IOException {
                String body = readAll(ex.getRequestBody());
                String q = ex.getRequestURI().getQuery();
                String resp = ex.getRequestMethod() + "|" + q + "|" + body + "|" + ex.getAttribute("filtered");
                byte[] out = resp.getBytes(StandardCharsets.UTF_8);
                ex.getResponseHeaders().add("X-Reply", "yes");
                ex.sendResponseHeaders(200, out.length);
                try (OutputStream os = ex.getResponseBody()) {
                    os.write(out);
                }
            }
        });
        ctx.getFilters().add(new Filter() {
            @Override
            public void doFilter(HttpExchange exchange, Chain chain) throws IOException {
                exchange.setAttribute("filtered", "true");
                chain.doFilter(exchange);
            }
            @Override
            public String description() { return "tag-filter"; }
        });
        server.start();
        try {
            int port = server.getAddress().getPort();
            URL url = new URL("http://127.0.0.1:" + port + "/echo?k=v");
            HttpURLConnection conn = (HttpURLConnection) url.openConnection();
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            try (OutputStream os = conn.getOutputStream()) {
                os.write("ping-body".getBytes(StandardCharsets.UTF_8));
            }
            int code = conn.getResponseCode();
            String replyHdr = conn.getHeaderField("X-Reply");
            String body = readAll(conn.getInputStream());
            System.out.println("CODE:" + code + "|HDR:" + replyHdr + "|BODY:" + body);
        } finally {
            server.stop(0);
        }
    }
}
