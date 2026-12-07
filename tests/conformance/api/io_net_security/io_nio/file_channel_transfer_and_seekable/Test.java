import java.io.PipedInputStream;
import java.io.PipedOutputStream;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.channels.SeekableByteChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;

public class Test {
    public static void main(String[] args) throws Exception {
        Path src = Files.createTempFile("conformance-fc-src-", ".bin");
        Path dst = Files.createTempFile("conformance-fc-dst-", ".bin");
        try {
            byte[] payload = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".getBytes(StandardCharsets.UTF_8);
            Files.write(src, payload);
            try (FileChannel in = FileChannel.open(src, StandardOpenOption.READ);
                 FileChannel out = FileChannel.open(dst, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
                long transferred = in.transferTo(10, 16, out);
                System.out.println("TRANSFER_TO:" + transferred + "|SIZE:" + out.size());
                // Positional write without moving channel position
                out.write(ByteBuffer.wrap("!!".getBytes(StandardCharsets.UTF_8)), 2);
                out.truncate(12);
                System.out.println("AFTER_TRUNC:" + out.size());
            }
            try (SeekableByteChannel sbc = Files.newByteChannel(dst, StandardOpenOption.READ)) {
                ByteBuffer buf = ByteBuffer.allocate((int) sbc.size());
                sbc.read(buf);
                System.out.println("CONTENT:" + new String(buf.array(), StandardCharsets.UTF_8));
            }
        } finally {
            Files.deleteIfExists(src);
            Files.deleteIfExists(dst);
        }

        // Piped streams across threads
        final PipedOutputStream pos = new PipedOutputStream();
        final PipedInputStream pis = new PipedInputStream(pos);
        Thread writer = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    pos.write("piped-stream-ok".getBytes(StandardCharsets.UTF_8));
                    pos.close();
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            }
        });
        writer.start();
        byte[] buf = new byte[64];
        int total = 0;
        int n;
        while ((n = pis.read(buf, total, buf.length - total)) != -1) {
            total += n;
        }
        pis.close();
        writer.join();
        System.out.println("PIPED:" + new String(buf, 0, total, StandardCharsets.UTF_8));
    }
}
