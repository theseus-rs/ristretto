import jdk.jfr.Category;
import jdk.jfr.Event;
import jdk.jfr.Label;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import java.nio.file.Path;

public class RecordSample {
    @Name("conformance.SampleEvent")
    @Label("Conformance Sample Event")
    @Category("Conformance")
    static final class SampleEvent extends Event {
        @Label("Message")
        String message;
        @Label("Code")
        int code;
    }

    public static void main(String[] args) throws Exception {
        Path out = Path.of(args[0]);
        try (Recording rec = new Recording()) {
            rec.enable(SampleEvent.class);
            rec.start();
            for (int i = 0; i < 3; i++) {
                SampleEvent ev = new SampleEvent();
                ev.message = "event-" + i;
                ev.code = 100 + i;
                ev.commit();
            }
            rec.stop();
            rec.dump(out);
        }
    }
}
