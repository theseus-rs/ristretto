import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        try (ServerSocket server = new ServerSocket(0, 10, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread srv = new Thread(() -> {
                try (Socket s = server.accept();
                     BufferedReader r = new BufferedReader(new InputStreamReader(s.getInputStream(), StandardCharsets.US_ASCII));
                     OutputStream out = s.getOutputStream()) {
                    String reqLine = r.readLine();
                    int contentLen = 0;
                    String line;
                    while ((line = r.readLine()) != null && !line.isEmpty()) {
                        if (line.toLowerCase().startsWith("content-length:")) {
                            contentLen = Integer.parseInt(line.substring(15).trim());
                        }
                    }
                    char[] bodyChars = new char[contentLen];
                    int read = 0;
                    while (read < contentLen) {
                        int n = r.read(bodyChars, read, contentLen - read);
                        if (n < 0) break;
                        read += n;
                    }
                    String respBody = reqLine.split(" ")[0] + ":" + new String(bodyChars, 0, read);
                    byte[] respBytes = respBody.getBytes(StandardCharsets.UTF_8);
                    String headers = "HTTP/1.1 200 OK\r\n"
                        + "X-Test: ristretto\r\n"
                        + "Content-Length: " + respBytes.length + "\r\n"
                        + "Connection: close\r\n\r\n";
                    out.write(headers.getBytes(StandardCharsets.US_ASCII));
                    out.write(respBytes);
                    out.flush();
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            srv.start();

            URL url = new URL("http://127.0.0.1:" + port + "/echo");
            HttpURLConnection conn = (HttpURLConnection) url.openConnection();
            conn.setRequestMethod("POST");
            conn.setDoOutput(true);
            try (OutputStream os = conn.getOutputStream()) {
                os.write("payload-123".getBytes(StandardCharsets.UTF_8));
            }
            Checks.assertEquals(conn.getResponseCode(), 200, "HTTP 200");
            Checks.assertEquals(conn.getHeaderField("X-Test"), "ristretto", "custom header");
            String body = new String(Checks.readAllBytes(conn.getInputStream()), StandardCharsets.UTF_8);
            Checks.assertEquals(body, "POST:payload-123", "echo body");
            conn.disconnect();
            srv.join(5000);
        }
        System.out.println("API.NET.HTTP_URL_CONNECTION passed");
    }
}
