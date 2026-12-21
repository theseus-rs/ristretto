import jdk.jfr.Event;
import jdk.jfr.Label;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import java.nio.file.Path;

public class RecordSample {
    @Name("conformance.MetaEvent")
    @Label("Conformance Meta Event")
    static final class MetaEvent extends Event {
        @Label("Counter")
        long counter;
    }

    public static void main(String[] args) throws Exception {
        Path out = Path.of(args[0]);
        try (Recording rec = new Recording()) {
            rec.enable(MetaEvent.class);
            rec.start();
            MetaEvent ev = new MetaEvent();
            ev.counter = 777L;
            ev.commit();
            rec.stop();
            rec.dump(out);
        }
    }
}
