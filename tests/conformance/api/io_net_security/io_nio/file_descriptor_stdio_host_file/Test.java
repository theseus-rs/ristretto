import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.SyncFailedException;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;

public class Test {
    private static byte[] readRemaining(FileInputStream in) throws IOException {
        byte[] buf = new byte[32];
        int total = 0;
        int n;
        while ((n = in.read(buf, total, buf.length - total)) != -1) {
            total += n;
        }
        byte[] out = new byte[total];
        System.arraycopy(buf, 0, out, 0, total);
        return out;
    }

    public static void main(String[] args) throws Exception {
        FileDescriptor.in.sync();
        FileDescriptor.out.sync();
        FileDescriptor.err.sync();

        boolean invalidSyncFailed = false;
        try {
            new FileDescriptor().sync();
        } catch (SyncFailedException expected) {
            invalidSyncFailed = true;
        }
        System.out.println("sync=ok|invalid=" + invalidSyncFailed);

        FileInputStream in = new FileInputStream(FileDescriptor.in);
        FileChannel inChannel = in.getChannel();
        int first = in.read();
        long pos = inChannel.position();
        int remaining = in.available();
        long delta = in.skip(2);
        int fourth = in.read();
        if (first != '0' || pos != 1 || remaining != 19 || delta != 2 || fourth != '3') {
            throw new AssertionError("stdin cursor: " + first + "," + pos + "," + remaining
                    + "," + delta + "," + fourth);
        }
        inChannel.position(0);
        int avail0 = in.available();
        long skipped = in.skip(5);
        int avail1 = in.available();
        System.out.println("skip=" + avail0 + "," + skipped + "," + avail1);

        long size = inChannel.size();
        long pos0 = inChannel.position();

        ByteBuffer preadBuf = ByteBuffer.allocate(4);
        int nPread = inChannel.read(preadBuf, 0);
        long posAfterPread = inChannel.position();
        System.out.println("pread=" + size + "," + pos0 + "," + nPread + ":"
                + new String(preadBuf.array(), StandardCharsets.UTF_8) + ",pos=" + posAfterPread);

        ByteBuffer readBuf = ByteBuffer.allocate(5);
        int nRead = inChannel.read(readBuf);
        ByteBuffer v1 = ByteBuffer.allocate(2);
        ByteBuffer v2 = ByteBuffer.allocate(2);
        long nReadV = inChannel.read(new ByteBuffer[] {v1, v2});
        System.out.println("read=" + nRead + ":" + new String(readBuf.array(), StandardCharsets.UTF_8)
                + "|readv=" + nReadV + ":"
                + new String(v1.array(), StandardCharsets.UTF_8) + "+"
                + new String(v2.array(), StandardCharsets.UTF_8)
                + "|pos=" + inChannel.position());

        inChannel.position(12);
        long posAfterSeek = inChannel.position();

        Path dst = Files.createTempFile("conformance-stdio-tfrom-", ".bin");
        try {
            try (FileChannel dstChannel = FileChannel.open(
                    dst, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
                long transferred = dstChannel.transferFrom(inChannel, 0, 4);
                System.out.println("transfer_from=" + posAfterSeek + "," + transferred
                        + ",pos=" + inChannel.position()
                        + ":" + new String(Files.readAllBytes(dst), StandardCharsets.UTF_8));
            }
        } finally {
            Files.deleteIfExists(dst);
        }

        FileLock inLock = inChannel.tryLock(0, 4, true);
        boolean inLocked = inLock != null && inLock.isShared() && inLock.isValid();
        if (inLock != null) {
            inLock.release();
        }
        System.out.println("in_lock=" + inLocked);

        String tail;
        try {
            Method readN = FileInputStream.class.getMethod("readNBytes", int.class);
            Method readAll = FileInputStream.class.getMethod("readAllBytes");
            byte[] p1 = (byte[]) readN.invoke(in, 2);
            byte[] p2 = (byte[]) readAll.invoke(in);
            tail = new String(p1, StandardCharsets.UTF_8) + "+"
                    + new String(p2, StandardCharsets.UTF_8);
        } catch (NoSuchMethodException java8) {
            String rest = new String(readRemaining(in), StandardCharsets.UTF_8);
            tail = rest.substring(0, 2) + "+" + rest.substring(2);
        } catch (InvocationTargetException wrapped) {
            Throwable cause = wrapped.getCause();
            if (cause instanceof Exception) {
                throw (Exception) cause;
            }
            throw wrapped;
        }
        System.out.println("tail=" + tail + "|avail=" + in.available() + "|eof=" + in.read());

        FileOutputStream err = new FileOutputStream(FileDescriptor.err);
        FileChannel errChannel = err.getChannel();
        long errBefore = errChannel.size();
        int errW = errChannel.write(ByteBuffer.wrap("host-err-".getBytes(StandardCharsets.UTF_8)));
        long errWV = errChannel.write(new ByteBuffer[] {
                ByteBuffer.wrap("ok".getBytes(StandardCharsets.UTF_8)),
                ByteBuffer.wrap("\n".getBytes(StandardCharsets.UTF_8))
        });
        errChannel.force(true);
        errChannel.force(false);
        long errDelta = errChannel.size() - errBefore;
        boolean errPosAtEnd = errChannel.position() == errChannel.size();
        FileLock errLock = errChannel.tryLock();
        boolean errLocked = errLock != null && !errLock.isShared() && errLock.isValid();
        if (errLock != null) {
            errLock.release();
        }
        err.write("still-open\n".getBytes(StandardCharsets.UTF_8));
        System.out.println("err=" + errW + "," + errWV + ",delta=" + errDelta
                + ",at_end=" + errPosAtEnd + ",lock=" + errLocked
                + ",in_open=" + (in.available() == 0));
    }
}
