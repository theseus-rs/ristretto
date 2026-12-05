import java.nio.file.Files;
import java.nio.file.Path;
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
                recording.start();
                emitCustomEvent(0);
                emitCustomEvent(1);
                recording.stop();
                recording.dump(jfrPath);
            }

            List<RecordedEvent> allEvents = RecordingFile.readAllEvents(jfrPath);
            int customCount = 0;
            for (RecordedEvent ev : allEvents) {
                if (!"conformance.CustomEvent".equals(ev.getEventType().getName())) {
                    continue;
                }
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
            System.out.println("customCount=" + customCount);
        } finally {
            Files.deleteIfExists(jfrPath);
        }
    }
}
