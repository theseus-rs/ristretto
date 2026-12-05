import java.io.FileOutputStream;
import java.nio.file.Path;
import jdk.jfr.Recording;

class ViewEvents {
    static final class ContendedLock { }

    static void recordContention() throws Exception {
        ContendedLock lock = new ContendedLock();
        Thread thread = new Thread(() -> {
            synchronized (lock) { lock.notifyAll(); }
        }, "view-contender");
        synchronized (lock) {
            thread.start();
            long deadline = System.nanoTime() + 10_000_000_000L;
            while (thread.getState() != Thread.State.BLOCKED) {
                if (System.nanoTime() > deadline) throw new AssertionError("worker never blocked");
                Thread.sleep(1);
            }
        }
        thread.join();
    }

    public static void main(String[] args) throws Exception {
        try (Recording recording = new Recording()) {
            recording.enable("jdk.FileWrite").withoutThreshold();
            recording.enable("jdk.JavaExceptionThrow").withStackTrace();
            recording.enable("jdk.JavaMonitorEnter").withoutThreshold().withStackTrace();
            for (String event : new String[]{"jdk.BooleanFlag", "jdk.InitialSystemProperty",
                    "jdk.OSInformation", "jdk.CPUInformation", "jdk.PhysicalMemory",
                    "jdk.ThreadAllocationStatistics"}) {
                recording.enable(event).with("period", "endChunk");
            }
            recording.start();
            recordContention();
            try (FileOutputStream out = new FileOutputStream("view-payload.bin")) {
                out.write(new byte[16]);
                out.write(new byte[32]);
            }
            for (int i = 0; i < 3; i++) {
                try {
                    throw new IllegalStateException("view-test-message");
                } catch (IllegalStateException expected) { }
            }
            recording.stop();
            recording.dump(Path.of("views.jfr"));
        }
    }
}
