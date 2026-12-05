import java.nio.file.Path;
import java.nio.file.Paths;
import jdk.jfr.Event;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import jdk.jfr.StackTrace;

public class Test {

    @Name("ristretto.InteropEvent")
    @StackTrace(true)
    static class InteropEvent extends Event {
        int value;
        String label;
        Class<?> kind;
        Thread owner;
    }

    @Name("ristretto.BufferEvent")
    @StackTrace(false)
    static class BufferEvent extends Event {
        int sequence;
        long stamp;
        String label;
    }

    private static final int EVENT_COUNT = 1024;
    private static final long STAMP = 0x1234567800000000L;

    public static void main(String[] args) throws Exception {
        int sequence = 0;
        try (RecordingFile recording = new RecordingFile(Paths.get(args[0]))) {
            while (recording.hasMoreEvents()) {
                RecordedEvent event = recording.readEvent();
                if (!event.getEventType().getName().equals("ristretto.BufferEvent")) continue;
                if (event.getInt("sequence") != sequence || event.getLong("stamp") != STAMP + sequence
                        || !event.getString("label").equals((sequence & 1) == 0 ? "even" : "odd")) {
                    throw new AssertionError("corrupt or out-of-order event " + sequence + ": " + event);
                }
                sequence++;
            }
        }
        if (sequence != EVENT_COUNT) throw new AssertionError("events read: " + sequence);
    }

    public static String recordToFile() throws Exception {
        Path dest = Paths.get(System.getProperty("jfr.out.path"));
        try (Recording rec = new Recording()) {
            rec.setName("interop");
            rec.setToDisk(true);
            rec.enable(InteropEvent.class).withStackTrace();
            rec.enable(BufferEvent.class).withoutStackTrace();
            rec.start();
            InteropEvent ev = new InteropEvent();
            ev.begin();
            ev.value = 42;
            ev.label = "ristretto_jfr_interop_pooled_string_payload";
            ev.kind = Integer.class;
            ev.owner = Thread.currentThread();
            ev.end();
            ev.commit();
            for (int i = 0; i < EVENT_COUNT; i++) {
                BufferEvent event = new BufferEvent();
                event.sequence = i;
                event.stamp = STAMP + i;
                event.label = (i & 1) == 0 ? "even" : "odd";
                event.commit();
            }
            rec.stop();
            rec.dump(dest);
        }
        return "ok";
    }
}
