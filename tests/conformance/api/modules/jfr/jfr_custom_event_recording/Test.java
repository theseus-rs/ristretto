import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Comparator;
import java.util.List;
import jdk.jfr.Category;
import jdk.jfr.Description;
import jdk.jfr.Enabled;
import jdk.jfr.Event;
import jdk.jfr.FlightRecorder;
import jdk.jfr.Label;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import jdk.jfr.StackTrace;
import jdk.jfr.consumer.RecordedClass;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordedFrame;
import jdk.jfr.consumer.RecordedStackTrace;
import jdk.jfr.consumer.RecordedThread;
import jdk.jfr.consumer.RecordingFile;

public class Test {

    @Name("conformance.CustomEvent")
    @Label("Custom Event")
    @Category("Conformance")
    @Description("Exercises all JFR primitive, string, class, thread, and stack trace fields")
    @Enabled(true)
    @StackTrace(true)
    static class CustomEvent extends Event {
        boolean flag;
        byte b;
        short s;
        char c;
        int i;
        long l;
        float f;
        double d;
        String shortStr;
        String longStr;
        String emptyStr;
        String nullStr;
        Class<?> targetClass;
        Thread targetThread;
    }

    @Name("conformance.BufferedEvent")
    @StackTrace(false)
    static class BufferedEvent extends Event {
        int sequence;
        String payload;
        long trailer;
    }

    private static final int BUFFERED_COUNT = 24;

    private static String payload(int seq) {
        char[] data = new char[seq == BUFFERED_COUNT / 2 ? 12000 : 512 + seq];
        Arrays.fill(data, (char) ((seq % 2 == 0 ? 'a' : 0x03a0) + seq));
        return new String(data);
    }

    private static long trailer(int seq) {
        return 0x0123456789abcdefL ^ seq;
    }

    private static void emitBufferedEvents() {
        for (int i = 0; i < BUFFERED_COUNT; i++) {
            BufferedEvent event = new BufferedEvent();
            event.sequence = i;
            event.payload = payload(i);
            event.trailer = trailer(i);
            event.commit();
        }
    }

    private static void emitCustomEvent(int seq) {
        CustomEvent ev = new CustomEvent();
        ev.begin();
        ev.flag = (seq % 2 == 0);
        ev.b = (byte) (42 + seq);
        ev.s = (short) (1234 + seq);
        ev.c = (char) ('A' + seq);
        ev.i = 100_000 + seq;
        ev.l = 9_876_543_210L + seq;
        ev.f = 3.25f;
        ev.d = 2.75d;
        ev.shortStr = "hi" + seq;
        ev.longStr = "this_is_a_longer_pooled_string_constant_for_jfr_round_trip_" + seq;
        ev.emptyStr = "";
        ev.nullStr = null;
        ev.targetClass = String.class;
        ev.targetThread = Thread.currentThread();
        ev.end();
        ev.commit();
    }

    public static void main(String[] args) throws Exception {
        System.out.println("available=" + FlightRecorder.isAvailable());
        Path jfrPath = Files.createTempFile("jfr-custom-", ".jfr");
        try {
            try (Recording recording = new Recording()) {
                recording.setName("custom-test");
                recording.setToDisk(true);
                recording.enable(CustomEvent.class).withStackTrace();
                recording.enable(BufferedEvent.class).withoutStackTrace();
                recording.start();
                emitCustomEvent(0);
                emitBufferedEvents();
                emitCustomEvent(1);
                recording.stop();
                recording.dump(jfrPath);
            }

            List<RecordedEvent> allEvents = RecordingFile.readAllEvents(jfrPath);
            List<RecordedEvent> customEvents = new ArrayList<>();
            boolean[] seen = new boolean[BUFFERED_COUNT];
            int bufferedCount = 0;
            for (RecordedEvent ev : allEvents) {
                if ("conformance.BufferedEvent".equals(ev.getEventType().getName())) {
                    int seq = ev.getInt("sequence");
                    if (seq < 0 || seq >= seen.length || seen[seq]
                            || !payload(seq).equals(ev.getString("payload"))
                            || ev.getLong("trailer") != trailer(seq)) {
                        throw new AssertionError("corrupt buffered event " + seq);
                    }
                    seen[seq] = true;
                    bufferedCount++;
                    continue;
                }
                if ("conformance.CustomEvent".equals(ev.getEventType().getName())) {
                    customEvents.add(ev);
                }
            }
            // The consumer exposes physical buffer order. Compare the same logical records.
            customEvents.sort(Comparator.comparingInt(ev -> ev.getInt("i")));
            int customCount = 0;
            for (RecordedEvent ev : customEvents) {
                customCount++;
                RecordedClass rc = ev.getClass("targetClass");
                RecordedThread rt = ev.getThread("targetThread");
                RecordedThread et = ev.getThread();
                RecordedStackTrace st = ev.getStackTrace();
                boolean hasEmitFrame = false;
                if (st != null) {
                    for (RecordedFrame frame : st.getFrames()) {
                        if ("emitCustomEvent".equals(frame.getMethod().getName())) {
                            hasEmitFrame = true;
                            break;
                        }
                    }
                }
                System.out.println(
                    "ev[" + customCount + "]"
                        + " flag=" + ev.getBoolean("flag")
                        + " b=" + ev.getByte("b")
                        + " s=" + ev.getShort("s")
                        + " c=" + ev.getChar("c")
                        + " i=" + ev.getInt("i")
                        + " l=" + ev.getLong("l")
                        + " f=" + ev.getFloat("f")
                        + " d=" + ev.getDouble("d")
                        + " short=" + ev.getString("shortStr")
                        + " long=" + ev.getString("longStr")
                        + " empty=" + ("".equals(ev.getString("emptyStr")))
                        + " null=" + (ev.getString("nullStr") == null)
                        + " cls=" + (rc != null ? rc.getName() : "null")
                        + " targetThread=" + (rt != null ? rt.getJavaName() : "null")
                        + " eventThread=" + (et != null ? et.getJavaName() : "null")
                        + " hasEmitFrame=" + hasEmitFrame
                        + " durationNonNeg=" + (!ev.getDuration().isNegative())
                );
            }
            if (bufferedCount != BUFFERED_COUNT) throw new AssertionError("buffered count=" + bufferedCount);
            System.out.println("customCount=" + customCount);
        } finally {
            Files.deleteIfExists(jfrPath);
        }
    }
}
