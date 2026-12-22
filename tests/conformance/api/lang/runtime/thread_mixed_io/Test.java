import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;

public class Test {
    public static void main(String[] args) throws Exception {
        System.out.println("=== Mixed I/O Test ===");

        final Object lock = new Object();
        final File tempFile = java.nio.file.Files.createTempFile("io_test_", ".tmp").toFile();
        final boolean[] fileWritten = { false };

        Thread ioThread = new Thread(() -> {
            synchronized (lock) {
                System.out.println("IO Thread: Acquired lock, writing file...");
                try {
                    File f = tempFile;
                    try (FileOutputStream fos = new FileOutputStream(f)) {
                        String data = "Hello Ristretto IO";
                        // Simulate slow IO
                        for (char c : data.toCharArray()) {
                            fos.write(c);
                            try {
                                Thread.sleep(10);
                            } catch (InterruptedException e) {
                            }
                        }
                    }
                    fileWritten[0] = true;
                    // Notify while holding lock
                    lock.notify();
                    System.out.println("IO Thread: Notified, releasing lock upon exit");
                } catch (IOException e) {
                    e.printStackTrace();
                }
            }
        });

        Thread waiterThread = new Thread(() -> {
            synchronized (lock) {
                System.out.println("Waiter Thread: Acquired lock, waiting...");
                try {
                    while (!fileWritten[0]) {
                        lock.wait();
                    }
                    System.out.println("Waiter Thread: Woke up, file written: " + fileWritten[0]);
                } catch (InterruptedException e) {
                    System.out.println("Waiter Thread: Interrupted");
                }
            }
        });

        waiterThread.start();
        // Give waiter time to acquire lock and wait
        Thread.sleep(100);
        ioThread.start();

        ioThread.join();
        waiterThread.join();

        // Cleanup
        tempFile.delete();

        System.out.println("Mixed I/O Test PASSED");
    }
}
