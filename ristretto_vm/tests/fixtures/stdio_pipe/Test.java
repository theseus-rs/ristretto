import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;

public class Test extends Thread {
    private static final FileChannel channel = new FileInputStream(FileDescriptor.in).getChannel();
    private static Thread reader;
    private final boolean scatter;
    private static String result;
    private static boolean locking;
    private static volatile boolean enteringLock;

    public static void startLock() {
        locking = true;
        start(false);
    }

    public static boolean enteringLock() {
        return enteringLock;
    }

    private Test(boolean scatter) {
        this.scatter = scatter;
    }

    public static void start(boolean scatter) {
        reader = new Test(scatter);
        reader.start();
    }

    public static void startVirtual() throws Exception {
        reader = (Thread) Thread.class.getMethod("startVirtualThread", Runnable.class)
                .invoke(null, new Test(false));
    }

    @Override
    public void run() {
        ByteBuffer buf = ByteBuffer.allocate(1);
        try {
            if (locking) {
                enteringLock = true;
                channel.lock(0, 1, true);
                result = "lock unexpectedly succeeded";
                return;
            }
            if (scatter) {
                channel.read(new ByteBuffer[] {buf, ByteBuffer.allocate(1)});
            } else {
                channel.read(buf);
            }
            result = "read returned normally";
        } catch (IOException e) {
            result = e.getClass().getName();
        }
    }

    public static String finish(boolean interrupt) throws Exception {
        if (interrupt) {
            reader.interrupt();
        } else {
            channel.close();
        }
        reader.join();
        return result;
    }
}
