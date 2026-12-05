import java.nio.file.Path;
import java.nio.file.Paths;
import jdk.jfr.Event;
import jdk.jfr.FlightRecorder;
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

    public static String recordToFile() throws Exception {
        Path dest = Paths.get(System.getProperty("jfr.out.path"));
        try (Recording rec = new Recording()) {
            rec.setName("interop");
            rec.setToDisk(true);
            rec.enable(InteropEvent.class).withStackTrace();
            rec.start();
            InteropEvent ev = new InteropEvent();
            ev.begin();
            ev.value = 42;
            ev.label = "ristretto_jfr_interop_pooled_string_payload";
            ev.kind = Integer.class;
            ev.owner = Thread.currentThread();
            ev.end();
            ev.commit();
            rec.stop();
            rec.dump(dest);
        }
        return "ok";
    }
}
