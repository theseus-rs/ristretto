import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import jdk.jfr.Event;
import jdk.jfr.EventType;
import jdk.jfr.FlightRecorder;
import jdk.jfr.Name;
import jdk.jfr.Period;
import jdk.jfr.Recording;
import jdk.jfr.Registered;
import jdk.jfr.StackTrace;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

public class Test {
    private static boolean manualInitialized;

    @Registered(false)
    static class Manual extends Event {
        static { manualInitialized = true; }
    }

    @Name("conformance.ChunkBoundary")
    @Period("endChunk")
    @StackTrace(false)
    static class Boundary extends Event {
        int sequence;
    }

    private static List<Integer> record() throws Exception {
        Path file = Files.createTempFile("periodic-event", ".jfr");
        try (Recording recording = new Recording()) {
            recording.enable(Boundary.class).with("period", "endChunk");
            recording.start();
            recording.stop();
            recording.dump(file);
            List<Integer> values = new ArrayList<>();
            for (RecordedEvent event : RecordingFile.readAllEvents(file)) {
                if ("conformance.ChunkBoundary".equals(event.getEventType().getName())) {
                    values.add(event.getInt("sequence"));
                }
            }
            return values;
        } finally {
            Files.deleteIfExists(file);
        }
    }

    public static void main(String[] args) throws Exception {
        try {
            EventType.getEventType(Manual.class);
            throw new AssertionError("Manual event registered itself");
        } catch (IllegalStateException expected) {
            if (!manualInitialized) throw new AssertionError("Event type lookup skipped initialization");
        }
        AtomicInteger counter = new AtomicInteger();
        Runnable hook = () -> {
            Boundary event = new Boundary();
            event.sequence = counter.incrementAndGet();
            event.commit();
        };
        FlightRecorder.addPeriodicEvent(Boundary.class, hook);
        try {
            List<Integer> events = record();
            if (events.isEmpty() || !events.contains(counter.get())) {
                throw new AssertionError("endChunk event sequence: " + events + ", callbacks=" + counter);
            }
        } finally {
            if (!FlightRecorder.removePeriodicEvent(hook)) {
                throw new AssertionError("registered hook missing");
            }
        }
        if (FlightRecorder.removePeriodicEvent(hook)) {
            throw new AssertionError("removed twice");
        }
        int previous = counter.get();
        if (!record().isEmpty() || counter.get() != previous) {
            throw new AssertionError("removed hook was still active");
        }
        System.out.println("periodic event registration and removal passed");
    }
}
