import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.SyncFailedException;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;

public class Test {
    public static void main(String[] args) throws Exception {
        new FileOutputStream(FileDescriptor.out).getFD().sync();
        System.out.println("sync_out=ok");

        new FileOutputStream(FileDescriptor.err).getFD().sync();
        System.out.println("sync_err=ok");

        boolean inSyncFailed = false;
        try {
            FileDescriptor.in.sync();
        } catch (SyncFailedException expected) {
            inSyncFailed = true;
        }
        System.out.println("sync_in_failed=" + inSyncFailed);

        boolean invalidSyncFailed = false;
        try {
            new FileDescriptor().sync();
        } catch (SyncFailedException expected) {
            invalidSyncFailed = true;
        }
        System.out.println("sync_invalid_failed=" + invalidSyncFailed);

        FileInputStream in = new FileInputStream(FileDescriptor.in);
        FileChannel inChannel = in.getChannel();
        try {
            System.out.println("size=" + inChannel.size());
        } catch (IOException expected) {
            System.out.println("size=IOException");
        }

        try {
            System.out.println("skip=" + System.in.skip(10));
        } catch (IOException expected) {
            System.out.println("skip=IOException");
        }

        try {
            System.out.println("available=" + in.available());
        } catch (IOException expected) {
            System.out.println("available=IOException");
        }
        System.out.println("read=" + in.read());
        System.out.println("chan_read=" + inChannel.read(ByteBuffer.allocate(8)));
        System.out.println("chan_readv=" + inChannel.read(new ByteBuffer[] {
                ByteBuffer.allocate(4),
                ByteBuffer.allocate(4)
        }));
    }
}
