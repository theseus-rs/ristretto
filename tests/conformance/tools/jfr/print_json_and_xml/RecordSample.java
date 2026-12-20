import jdk.jfr.Event;
import jdk.jfr.Label;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import java.nio.file.Path;

public class RecordSample {
    @Name("conformance.JsonEvent")
    @Label("Conformance JSON Event")
    static final class JsonEvent extends Event {
        @Label("Payload")
        String payload;
    }

    public static void main(String[] args) throws Exception {
        Path out = Path.of(args[0]);
        try (Recording rec = new Recording()) {
            rec.enable(JsonEvent.class);
            rec.start();
            JsonEvent ev = new JsonEvent();
            ev.payload = "jfr-structured-ok";
            ev.commit();
            rec.stop();
            rec.dump(out);
        }
    }
}
