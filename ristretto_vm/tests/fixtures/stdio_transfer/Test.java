import java.io.*;
import java.nio.channels.*;

public class Test extends Thread {
    static FileChannel dest = new FileOutputStream(FileDescriptor.out).getChannel();
    static Test worker;
    static String status;
    final String path;
    Test(String path) { this.path = path; }

    public static void start(String path) {
        worker = new Test(path);
        worker.start();
    }

    public void run() {
        try (FileInputStream in = new FileInputStream(path)) {
            in.getChannel().transferTo(0, 16384, dest);
            status = "transfer returned normally";
        } catch (IOException e) {
            status = e.getClass().getName();
        }
    }

    public static String finish() throws Exception {
        dest.close();
        worker.join();
        return status;
    }

    public static long afterFileTransfer(String path, String target) throws Exception {
        try (FileInputStream in = new FileInputStream(path);
             FileOutputStream out = new FileOutputStream(target)) {
            FileChannel src = in.getChannel();
            if (src.transferTo(0, 1, out.getChannel()) != 1) {
                throw new AssertionError("first file transfer");
            }
            return src.transferTo(0, 16384, dest);
        }
    }
}
