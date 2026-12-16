import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

// Regression test verifying FileDescriptor.in, FileDescriptor.out, and FileDescriptor.err
// across FileDescriptor, FileInputStream, FileOutputStream, and FileChannel intrinsics.
public class Test {
    public static void main(String[] args) throws Exception {
        new FileOutputStream(FileDescriptor.out).getFD().sync();
        System.out.println("sync on stdout: ok");

        new FileOutputStream(FileDescriptor.err).getFD().sync();
        System.out.println("sync on stderr: ok");

        FileInputStream in = new FileInputStream(FileDescriptor.in);
        FileChannel inChannel = in.getChannel();
        FileChannel outChannel = new FileOutputStream(FileDescriptor.out).getChannel();

        try {
            long n = inChannel.size();
            if (n < 0) {
                throw new AssertionError("negative channel size: " + n);
            }
            System.out.println("channel size: ok");
        } catch (IOException e) {
            String msg = e.getMessage();
            if (msg != null && (msg.contains("bad fd") || msg.contains("File handle not found"))) {
                throw e;
            }
            System.out.println("channel size: ok");
        }

        long skipped = System.in.skip(10);
        if (skipped < 0 || skipped > 10) {
            throw new AssertionError("unexpected skip(10): " + skipped);
        }
        System.out.println("skip(10): ok");

        System.out.println("available: " + in.available());

        ByteBuffer readBuf = ByteBuffer.allocate(8);
        System.out.println("channel read EOF: " + inChannel.read(readBuf));

        ByteBuffer[] readBufs = { ByteBuffer.allocate(4), ByteBuffer.allocate(4) };
        System.out.println("channel readv EOF: " + inChannel.read(readBufs));

        int written = outChannel.write(
                ByteBuffer.wrap("channel write ok\n".getBytes(StandardCharsets.UTF_8)));
        System.out.println("channel write bytes: " + written);

        long writtenV = outChannel.write(new ByteBuffer[] {
            ByteBuffer.wrap("channel ".getBytes(StandardCharsets.UTF_8)),
            ByteBuffer.wrap("writev ok\n".getBytes(StandardCharsets.UTF_8))
        });
        System.out.println("channel writev bytes: " + writtenV);

        outChannel.force(true);
        outChannel.force(false);
        System.out.println("channel force: ok");

        Path temp = Files.createTempFile("ristretto-stdio-transfer-", ".txt");
        try {
            Files.write(temp, "transferTo stdout ok\n".getBytes(StandardCharsets.UTF_8));
            try (FileChannel src = FileChannel.open(temp)) {
                long transferred = src.transferTo(0, src.size(), outChannel);
                System.out.println("transferTo bytes: " + transferred);
            }
        } finally {
            Files.deleteIfExists(temp);
        }
    }
}
