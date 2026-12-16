import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.SyncFailedException;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;

public class Test {
    private static byte[] readAllStreamBytes(FileInputStream in) throws IOException {
        byte[] buf = new byte[64];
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
        System.out.println("valid="
                + FileDescriptor.in.valid() + ","
                + FileDescriptor.out.valid() + ","
                + FileDescriptor.err.valid() + ","
                + new FileDescriptor().valid());

        boolean invalidSyncFailed = false;
        try {
            new FileDescriptor().sync();
        } catch (SyncFailedException expected) {
            invalidSyncFailed = true;
        }
        System.out.println("invalid_sync=" + invalidSyncFailed);

        FileDescriptor.out.sync();
        FileDescriptor.err.sync();
        new FileOutputStream(FileDescriptor.out).getFD().sync();
        new FileOutputStream(FileDescriptor.err).getFD().sync();
        System.out.println("sync_out_err=ok");

        FileInputStream in = new FileInputStream(FileDescriptor.in);
        int first = in.read();
        byte[] three = new byte[3];
        int nThree = in.read(three);
        System.out.println("fis_read=" + (char) first + "|" + nThree + ":"
                + new String(three, StandardCharsets.UTF_8));

        FileChannel inChannel = in.getChannel();
        ByteBuffer b4 = ByteBuffer.allocate(4);
        int n4 = inChannel.read(b4);
        System.out.println("chan_read=" + n4 + ":" + new String(b4.array(), StandardCharsets.UTF_8));

        ByteBuffer v1 = ByteBuffer.allocate(2);
        ByteBuffer v2 = ByteBuffer.allocate(3);
        long nv = inChannel.read(new ByteBuffer[] {v1, v2});
        System.out.println("chan_readv=" + nv + ":"
                + new String(v1.array(), StandardCharsets.UTF_8) + "+"
                + new String(v2.array(), StandardCharsets.UTF_8));

        String spec = System.getProperty("java.specification.version");
        int major = spec.startsWith("1.")
                ? Integer.parseInt(spec.substring(2))
                : Integer.parseInt(spec);
        String tail;
        // JDK 17 and 21 FileInputStream.readNBytes/readAllBytes call position0() without guarding
        // via isRegularFile0() (JDK-8341666, fixed in JDK 25), so non-seekable streams throw ESPIPE.
        if (major == 11 || major >= 25) {
            try {
                Method readN = FileInputStream.class.getMethod("readNBytes", int.class);
                Method readAll = FileInputStream.class.getMethod("readAllBytes");
                byte[] p1 = (byte[]) readN.invoke(in, 3);
                byte[] p2 = (byte[]) readAll.invoke(in);
                byte[] empty = (byte[]) readN.invoke(in, 4);
                tail = new String(p1, StandardCharsets.UTF_8) + "+"
                        + new String(p2, StandardCharsets.UTF_8) + "|empty=" + empty.length;
            } catch (InvocationTargetException wrapped) {
                Throwable cause = wrapped.getCause();
                if (cause instanceof Exception) {
                    throw (Exception) cause;
                }
                throw wrapped;
            }
        } else {
            byte[] rest = readAllStreamBytes(in);
            String full = new String(rest, StandardCharsets.UTF_8);
            tail = full.substring(0, 3) + "+" + full.substring(3) + "|empty=0";
        }
        System.out.println("tail=" + tail);

        ByteBuffer eof1 = ByteBuffer.allocate(4);
        ByteBuffer[] eofV = {ByteBuffer.allocate(2), ByteBuffer.allocate(2)};
        System.out.println("eof=" + in.read() + "," + inChannel.read(eof1) + "," + inChannel.read(eofV));

        FileChannel outChannel = new FileOutputStream(FileDescriptor.out).getChannel();
        int written = outChannel.write(
                ByteBuffer.wrap("CHAN_WRITE\n".getBytes(StandardCharsets.UTF_8)));
        long writtenV = outChannel.write(new ByteBuffer[] {
                ByteBuffer.wrap("CHAN_".getBytes(StandardCharsets.UTF_8)),
                ByteBuffer.wrap("WRITEV\n".getBytes(StandardCharsets.UTF_8))
        });
        outChannel.force(true);
        outChannel.force(false);
        System.out.println("out_channel=" + written + "," + writtenV);

        FileChannel errChannel = new FileOutputStream(FileDescriptor.err).getChannel();
        int errWritten = errChannel.write(
                ByteBuffer.wrap("err1".getBytes(StandardCharsets.UTF_8)));
        long errWrittenV = errChannel.write(new ByteBuffer[] {
                ByteBuffer.wrap("err".getBytes(StandardCharsets.UTF_8)),
                ByteBuffer.wrap("2\n".getBytes(StandardCharsets.UTF_8))
        });
        errChannel.force(true);
        errChannel.force(false);
        System.out.println("err_channel=" + errWritten + "," + errWrittenV);

        Path temp = Files.createTempFile("conformance-stdio-transfer-", ".txt");
        try {
            Files.write(temp, "TRANSFER_TO_OUT\n".getBytes(StandardCharsets.UTF_8));
            try (FileChannel src = FileChannel.open(temp)) {
                long transferred = src.transferTo(0, src.size(), outChannel);
                System.out.println("transfer_to=" + transferred);
            }
        } finally {
            Files.deleteIfExists(temp);
        }
    }
}
