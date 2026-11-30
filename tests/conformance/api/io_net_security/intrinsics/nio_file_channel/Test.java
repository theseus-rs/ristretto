import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
public class Test {
    public static void main(String[] args) throws Exception {
        Path p = Files.createTempFile("ristretto-fc-", ".tmp");
        try {
            try (FileChannel fc = FileChannel.open(p, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
                fc.write(ByteBuffer.wrap("abcdefgh".getBytes(StandardCharsets.UTF_8)));
                fc.truncate(5);
                ByteBuffer dst = ByteBuffer.allocate(5);
                fc.read(dst, 0);
                if (!"abcde".equals(new String(dst.array(), StandardCharsets.UTF_8))) throw new AssertionError("fc read");
            }
            if (!"abcde".equals(new String(Files.readAllBytes(p), StandardCharsets.UTF_8))) throw new AssertionError("Files.readAllBytes");
        } finally { Files.deleteIfExists(p); }
        System.out.println("API.STDLIB.NIO_FILE_CHANNEL passed");
    }
}
