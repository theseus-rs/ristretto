package dev.ristretto.bench;

import com.sun.net.httpserver.HttpServer;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.URI;
import java.net.http.HttpClient;
import java.net.http.HttpRequest;
import java.net.http.HttpResponse;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.zip.GZIPOutputStream;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import org.openjdk.jmh.annotations.Benchmark;
import org.openjdk.jmh.annotations.BenchmarkMode;
import org.openjdk.jmh.annotations.Fork;
import org.openjdk.jmh.annotations.Measurement;
import org.openjdk.jmh.annotations.Mode;
import org.openjdk.jmh.annotations.OutputTimeUnit;
import org.openjdk.jmh.annotations.Scope;
import org.openjdk.jmh.annotations.Setup;
import org.openjdk.jmh.annotations.State;
import org.openjdk.jmh.annotations.TearDown;
import org.openjdk.jmh.annotations.Warmup;

@BenchmarkMode(Mode.AverageTime)
@OutputTimeUnit(TimeUnit.MICROSECONDS)
@Warmup(iterations = 2, time = 1)
@Measurement(iterations = 4, time = 1)
@Fork(1)
@State(Scope.Benchmark)
public class IoCryptoHttpBench {
    private byte[] payload16k;
    private SecretKey aesKey;
    private byte[] gcmIv;
    private Path tempFile;
    private HttpServer server;
    private HttpClient client;
    private HttpRequest pingReq;

    @Setup
    public void setup() throws Exception {
        payload16k = new byte[16 * 1024];
        new SecureRandom().nextBytes(payload16k);
        KeyGenerator kg = KeyGenerator.getInstance("AES");
        kg.init(256);
        aesKey = kg.generateKey();
        gcmIv = new byte[12];
        new SecureRandom().nextBytes(gcmIv);

        tempFile = Files.createTempFile("ristretto-jmh-io-", ".bin");
        Files.write(tempFile, payload16k);

        server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        byte[] body = "{\"status\":\"ok\"}".getBytes(StandardCharsets.UTF_8);
        server.createContext("/ping", exchange -> {
            exchange.getResponseHeaders().add("Content-Type", "application/json");
            exchange.sendResponseHeaders(200, body.length);
            try (OutputStream os = exchange.getResponseBody()) {
                os.write(body);
            }
        });
        server.setExecutor(Executors.newCachedThreadPool());
        server.start();
        int port = server.getAddress().getPort();
        client = HttpClient.newHttpClient();
        pingReq = HttpRequest.newBuilder(URI.create("http://127.0.0.1:" + port + "/ping")).GET().build();
    }

    @TearDown
    public void tearDown() throws IOException {
        if (server != null) server.stop(0);
        if (tempFile != null) Files.deleteIfExists(tempFile);
    }

    @Benchmark
    public int sha256Digest16k() throws Exception {
        MessageDigest md = MessageDigest.getInstance("SHA-256");
        return md.digest(payload16k).length;
    }

    @Benchmark
    public int aes256GcmEncrypt16k() throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, aesKey, new GCMParameterSpec(128, gcmIv));
        return cipher.doFinal(payload16k).length;
    }

    @Benchmark
    public int gzipCompress16k() throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream(16384);
        try (GZIPOutputStream gz = new GZIPOutputStream(out)) {
            gz.write(payload16k);
        }
        return out.size();
    }

    @Benchmark
    public int fileChannelRead16k() throws IOException {
        ByteBuffer buf = ByteBuffer.allocate(16384);
        try (FileChannel ch = FileChannel.open(tempFile, StandardOpenOption.READ)) {
            int total = 0;
            while (buf.hasRemaining()) {
                int r = ch.read(buf);
                if (r < 0) break;
                total += r;
            }
            return total;
        }
    }

    @Benchmark
    public int httpLoopbackRequest() throws Exception {
        HttpResponse<byte[]> resp = client.send(pingReq, HttpResponse.BodyHandlers.ofByteArray());
        return resp.statusCode() + resp.body().length;
    }
}
