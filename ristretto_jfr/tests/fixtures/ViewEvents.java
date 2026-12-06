import java.io.DataInputStream;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.file.Path;
import java.util.Locale;
import jdk.jfr.Recording;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

class ViewEvents {
    @jdk.jfr.Name("ristretto.ReportDelay")
    @jdk.jfr.Label("Report Delay")
    static final class ReportDelay extends jdk.jfr.Event { }

    @jdk.jfr.Name("ristretto.ReportNote")
    @jdk.jfr.Category({"Fixture", "Notes"})
    static final class ReportNote extends jdk.jfr.Event {
        int sequence;
        Thread owner;
        static void record(int sequence, Thread owner) {
            ReportNote note = new ReportNote();
            note.sequence = sequence;
            note.owner = owner;
            note.commit();
        }
    }

    static final class ContendedLock { }

    static final class AllocationSlot { }
    static volatile AllocationSlot[] allocation;

    static void recordAllocations() {
        // Each array is larger than a TLAB in the fixture's 32 MB initial heap.
        for (int i = 0; i < 6; i++) {
            allocation = new AllocationSlot[1024 * 1024];
        }
    }

    static void recordSocketIO() throws Exception {
        InetAddress host = InetAddress.getByAddress("view-loopback", new byte[] {127, 0, 0, 1});
        try (ServerSocket listener = new ServerSocket(0, 1, host);
             Socket client = new Socket(host, listener.getLocalPort());
             Socket server = listener.accept()) {
            client.getOutputStream().write(new byte[36]);
            new DataInputStream(server.getInputStream()).readFully(new byte[36]);
            server.getOutputStream().write(new byte[24]);
            new DataInputStream(client.getInputStream()).readFully(new byte[24]);
        }
    }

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
            recording.enable(ReportDelay.class).withoutThreshold();
            recording.enable(ReportNote.class);
            recording.enable("jdk.GarbageCollection").withoutThreshold();
            recording.enable("jdk.ObjectAllocationOutsideTLAB").withStackTrace();
            recording.enable("jdk.SocketRead").withoutThreshold();
            recording.enable("jdk.SocketWrite").withoutThreshold();
            recording.enable("jdk.FileRead").withoutThreshold();
            recording.enable("jdk.FileWrite").withoutThreshold();
            recording.enable("jdk.JavaExceptionThrow").withStackTrace();
            recording.enable("jdk.JavaMonitorEnter").withoutThreshold().withStackTrace();
            for (String event : new String[]{"jdk.BooleanFlag", "jdk.InitialSystemProperty", "jdk.JVMInformation",
                    "jdk.OSInformation", "jdk.CPUInformation", "jdk.PhysicalMemory",
                    "jdk.ThreadAllocationStatistics", "jdk.GCConfiguration", "jdk.GCHeapConfiguration",
                    "jdk.CompilerConfiguration", "jdk.GCTLABConfiguration"}) {
                recording.enable(event).with("period", "endChunk");
            }
            recording.start();
            for (int millis : new int[] {2, 8}) {
                ReportDelay delay = new ReportDelay();
                delay.begin();
                Thread.sleep(millis);
                delay.commit();
            }
            Thread main = Thread.currentThread();
            ReportNote.record(1, main);
            Thread reporter = new Thread(() -> ReportNote.record(2, main), "view-reporter");
            reporter.start();
            reporter.join();
            recordContention();
            Thread allocator = new Thread(ViewEvents::recordAllocations, "view-allocator");
            allocator.start();
            allocator.join();
            recordSocketIO();
            try (FileOutputStream out = new FileOutputStream("view-payload.bin")) {
                out.write(new byte[16]);
                out.write(new byte[32]);
            }
            try (DataInputStream in = new DataInputStream(new FileInputStream("view-payload.bin"))) {
                in.readFully(new byte[48]);
            }
            System.gc();
            for (int i = 0; i < 3; i++) {
                try {
                    throw new IllegalStateException("view-test-message");
                } catch (IllegalStateException expected) { }
            }
            recording.stop();
            recording.dump(Path.of("views.jfr"));
        }
        long bytes = 0;
        int samples = 0;
        long delaySum = 0;
        long delayMax = 0;
        int delays = 0;
        for (RecordedEvent event : RecordingFile.readAllEvents(Path.of("views.jfr"))) {
            if (event.getEventType().getName().equals("ristretto.ReportDelay")) {
                long nanos = event.getDuration().toNanos();
                delaySum += nanos;
                delayMax = Math.max(delayMax, nanos);
                delays++;
            }
            if (event.getEventType().getName().equals("jdk.ObjectAllocationOutsideTLAB") &&
                    event.getClass("objectClass").getName().equals(AllocationSlot[].class.getName())) {
                bytes += event.getLong("allocationSize");
                samples++;
            }
        }
        if (delays != 2 || delayMax == 0) throw new AssertionError("expected two timed events");
        System.out.println("delay-nanos=" + delaySum / delays + " " + delayMax);
        System.out.printf(Locale.US, "vm-pid=%,d%n", ProcessHandle.current().pid());
        if (samples < 2) throw new AssertionError("expected multiple large allocations: " + samples);
        System.out.printf(Locale.ROOT, "allocated=%.1f MB%n", bytes / (1024.0 * 1024.0));
    }
}
