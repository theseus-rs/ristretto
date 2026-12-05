import java.io.InputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.util.Arrays;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.*;
import support.Checks;

public class Test {
    private static final int SOCKET_TIMEOUT_MS = 180_000;

    static SSLContext context(Path store) throws Exception {
        String password = "fixture-pass";
        String keytool = System.getProperty("os.name").startsWith("Windows") ? "keytool.exe" : "keytool";
        Process gen = new ProcessBuilder(Path.of(System.getProperty("java.home"), "bin", keytool).toString(),
                // The temporary store is read by both JVMs under coverage instrumentation.
                "-J-Dkeystore.pkcs12.certPbeIterationCount=1000",
                "-J-Dkeystore.pkcs12.keyPbeIterationCount=1000",
                "-J-Dkeystore.pkcs12.macIterationCount=1000",
                "-genkeypair", "-alias", "loopback", "-keyalg", "EC", "-keysize", "256", "-validity", "2",
                "-dname", "CN=localhost", "-ext", "SAN=dns:localhost", "-storetype", "PKCS12",
                "-keystore", store.toString(), "-storepass", password, "-keypass", password)
                .redirectErrorStream(true).start();
        String diagnostic;
        try (InputStream stream = gen.getInputStream()) {
            diagnostic = new String(stream.readAllBytes(), java.nio.charset.StandardCharsets.UTF_8);
        }
        Checks.assertEquals(0, gen.waitFor(), "create temporary loopback identity: " + diagnostic);
        KeyStore keys = KeyStore.getInstance("PKCS12");
        try (InputStream input = Files.newInputStream(store)) { keys.load(input, password.toCharArray()); }
        KeyManagerFactory km = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        km.init(keys, password.toCharArray());
        KeyStore anchors = KeyStore.getInstance("PKCS12");
        anchors.load(null, null);
        anchors.setCertificateEntry("localhost", keys.getCertificate("loopback"));
        TrustManagerFactory tm = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        tm.init(anchors);
        SSLContext ctx = SSLContext.getInstance("TLS");
        ctx.init(km.getKeyManagers(), tm.getTrustManagers(), null);
        return ctx;
    }

    static void exchange(SSLContext ctx, String protocol) throws Exception {
        InetAddress loopback = InetAddress.getLoopbackAddress();
        byte[] message = {0, 41, 127, -128, -1};
        try (SSLServerSocket server = (SSLServerSocket) ctx.getServerSocketFactory().createServerSocket(0, 1, loopback)) {
            server.setSoTimeout(SOCKET_TIMEOUT_MS);
            server.setEnabledProtocols(new String[]{protocol});
            server.setNeedClientAuth(true);
            SSLParameters parameters = server.getSSLParameters();
            parameters.setApplicationProtocols(new String[]{"fixture/1"});
            server.setSSLParameters(parameters);
            FutureTask<Void> peer = new FutureTask<>(() -> {
                try (SSLSocket socket = (SSLSocket) server.accept()) {
                    socket.setSoTimeout(SOCKET_TIMEOUT_MS);
                    socket.startHandshake();
                    Checks.assertEquals(protocol, socket.getSession().getProtocol(), "server protocol");
                    Checks.assertEquals("fixture/1", socket.getApplicationProtocol(), "server ALPN");
                    Checks.assertEquals("CN=localhost", socket.getSession().getPeerPrincipal().getName(), "authenticated client");
                    byte[] received = socket.getInputStream().readNBytes(message.length);
                    Checks.assertTrue(Arrays.equals(message, received), "server received encrypted application data");
                    socket.getOutputStream().write(received);
                }
                return null;
            });
            Thread thread = new Thread(peer, "loopback TLS peer");
            thread.setDaemon(true);
            thread.start();
            try (Socket plain = new Socket(loopback, server.getLocalPort());
                 SSLSocket client = (SSLSocket) ctx.getSocketFactory().createSocket(plain, "localhost", server.getLocalPort(), true)) {
                client.setSoTimeout(SOCKET_TIMEOUT_MS);
                client.setEnabledProtocols(new String[]{protocol});
                SSLParameters request = client.getSSLParameters();
                request.setEndpointIdentificationAlgorithm("HTTPS");
                request.setApplicationProtocols(new String[]{"fixture/2", "fixture/1"});
                client.setSSLParameters(request);
                client.startHandshake();
                client.getOutputStream().write(message);
                Checks.assertTrue(Arrays.equals(message, client.getInputStream().readNBytes(message.length)), "client echo");
                Checks.assertEquals(protocol, client.getSession().getProtocol(), "client protocol");
                Checks.assertEquals("fixture/1", client.getApplicationProtocol(), "client ALPN");
                Checks.assertEquals("CN=localhost", client.getSession().getPeerPrincipal().getName(), "authenticated server");
                Checks.assertEquals(-1, client.getInputStream().read(), "TLS close notification");
            }
            peer.get(SOCKET_TIMEOUT_MS, TimeUnit.MILLISECONDS);
        }
    }

    public static void main(String[] args) throws Exception {
        Path temp = Files.createTempDirectory("tls-loopback");
        Path store = temp.resolve("identity.p12");
        try {
            SSLContext ctx = context(store);
            exchange(ctx, "TLSv1.2");
            exchange(ctx, "TLSv1.3");
        } finally { Files.deleteIfExists(store); Files.deleteIfExists(temp); }
        System.out.println("API.SECURITY.TLS_LOOPBACK_HANDSHAKE passed");
    }
}
