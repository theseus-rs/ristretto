import java.io.*;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.WebSocket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.*;
import java.util.concurrent.*;

public class Test {
    private static void writeFrame(OutputStream out, int opcode, byte[] payload) throws IOException {
        out.write(0x80 | (opcode & 0x0F));
        out.write(payload.length & 0x7F); // payloads here are < 126 bytes
        out.write(payload);
        out.flush();
    }

    private static int[] readClientFrame(InputStream in, ByteArrayOutputStream payloadOut) throws IOException {
        int b0 = in.read();
        int b1 = in.read();
        if (b0 < 0 || b1 < 0) return null;
        int opcode = b0 & 0x0F;
        boolean masked = (b1 & 0x80) != 0;
        int len = b1 & 0x7F;
        byte[] mask = masked ? in.readNBytes(4) : null;
        byte[] data = in.readNBytes(len);
        if (masked) {
            for (int i = 0; i < data.length; i++) {
                data[i] = (byte) (data[i] ^ mask[i & 3]);
            }
        }
        payloadOut.reset();
        payloadOut.write(data);
        return new int[] { opcode, (b0 & 0x80) != 0 ? 1 : 0 };
    }

    public static void main(String[] args) throws Exception {
        try (ServerSocket server = new ServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            int port = server.getLocalPort();
            Thread srv = new Thread(() -> {
                try (Socket s = server.accept()) {
                    InputStream in = s.getInputStream();
                    OutputStream out = s.getOutputStream();
                    ByteArrayOutputStream hdrBuf = new ByteArrayOutputStream();
                    int p3 = 0, p2 = 0, p1 = 0, c;
                    while ((c = in.read()) != -1) {
                        hdrBuf.write(c);
                        if (p3 == '\r' && p2 == '\n' && p1 == '\r' && c == '\n') break;
                        p3 = p2; p2 = p1; p1 = c;
                    }
                    String key = "";
                    for (String line : hdrBuf.toString(StandardCharsets.ISO_8859_1).split("\r\n")) {
                        if (line.toLowerCase().startsWith("sec-websocket-key:")) {
                            key = line.substring("sec-websocket-key:".length()).trim();
                        }
                    }
                    MessageDigest sha1 = MessageDigest.getInstance("SHA-1");
                    String accept = Base64.getEncoder().encodeToString(
                            sha1.digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes(StandardCharsets.ISO_8859_1)));
                    String handshake = "HTTP/1.1 101 Switching Protocols\r\n"
                            + "Upgrade: websocket\r\n"
                            + "Connection: Upgrade\r\n"
                            + "Sec-WebSocket-Accept: " + accept + "\r\n\r\n";
                    out.write(handshake.getBytes(StandardCharsets.ISO_8859_1));
                    out.flush();

                    ByteArrayOutputStream payload = new ByteArrayOutputStream();
                    while (true) {
                        int[] frame = readClientFrame(in, payload);
                        if (frame == null) break;
                        int op = frame[0];
                        byte[] data = payload.toByteArray();
                        if (op == 1) { // text echo with prefix
                            String msg = "ECHO:" + new String(data, StandardCharsets.UTF_8);
                            writeFrame(out, 1, msg.getBytes(StandardCharsets.UTF_8));
                        } else if (op == 2) { // binary echo reversed
                            byte[] rev = new byte[data.length];
                            for (int i = 0; i < data.length; i++) rev[i] = data[data.length - 1 - i];
                            writeFrame(out, 2, rev);
                        } else if (op == 9) { // ping -> pong
                            writeFrame(out, 10, data);
                        } else if (op == 8) { // close echo
                            writeFrame(out, 8, data);
                            break;
                        }
                    }
                } catch (Exception ignored) {
                }
            });
            srv.setDaemon(true);
            srv.start();

            List<String> events = Collections.synchronizedList(new ArrayList<>());
            CountDownLatch textLatch = new CountDownLatch(1);
            CountDownLatch binLatch = new CountDownLatch(1);
            CountDownLatch pongLatch = new CountDownLatch(1);
            CountDownLatch closeLatch = new CountDownLatch(1);

            HttpClient client = HttpClient.newHttpClient();
            WebSocket ws = client.newWebSocketBuilder()
                    .buildAsync(URI.create("ws://127.0.0.1:" + port + "/ws"), new WebSocket.Listener() {
                        @Override
                        public CompletionStage<?> onText(WebSocket webSocket, CharSequence data, boolean last) {
                            events.add("TEXT:" + data);
                            textLatch.countDown();
                            webSocket.request(1);
                            return null;
                        }

                        @Override
                        public CompletionStage<?> onBinary(WebSocket webSocket, ByteBuffer data, boolean last) {
                            byte[] b = new byte[data.remaining()];
                            data.get(b);
                            events.add("BIN:" + Arrays.toString(b));
                            binLatch.countDown();
                            webSocket.request(1);
                            return null;
                        }

                        @Override
                        public CompletionStage<?> onPong(WebSocket webSocket, ByteBuffer message) {
                            byte[] b = new byte[message.remaining()];
                            message.get(b);
                            events.add("PONG:" + new String(b, StandardCharsets.UTF_8));
                            pongLatch.countDown();
                            webSocket.request(1);
                            return null;
                        }

                        @Override
                        public CompletionStage<?> onClose(WebSocket webSocket, int statusCode, String reason) {
                            events.add("CLOSE:" + statusCode + ":" + reason);
                            closeLatch.countDown();
                            return null;
                        }
                    }).get(30, TimeUnit.SECONDS);

            ws.sendText("hello-ws", true).get(15, TimeUnit.SECONDS);
            textLatch.await(15, TimeUnit.SECONDS);

            ws.sendBinary(ByteBuffer.wrap(new byte[] { 1, 2, 3, 4 }), true).get(15, TimeUnit.SECONDS);
            binLatch.await(15, TimeUnit.SECONDS);

            ws.sendPing(ByteBuffer.wrap("hb".getBytes(StandardCharsets.UTF_8))).get(15, TimeUnit.SECONDS);
            pongLatch.await(15, TimeUnit.SECONDS);

            ws.sendClose(WebSocket.NORMAL_CLOSURE, "bye").get(15, TimeUnit.SECONDS);
            closeLatch.await(15, TimeUnit.SECONDS);

            srv.join(10000);
            for (String e : events) {
                System.out.println(e);
            }
        }
    }
}
