import java.io.StringReader;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import jdk.jfr.AnnotationElement;
import jdk.jfr.Configuration;
import jdk.jfr.Event;
import jdk.jfr.EventFactory;
import jdk.jfr.EventType;
import jdk.jfr.FlightRecorder;
import jdk.jfr.Label;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import jdk.jfr.Registered;
import jdk.jfr.StackTrace;
import jdk.jfr.ValueDescriptor;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

public class Test {

    @Name("conformance.ManualEvent")
    @Registered(false)
    @StackTrace(false)
    static class ManualEvent extends Event {
        String note;
        int code;
    }

    public static void main(String[] args) throws Exception {
        String xml = "<configuration version='2.0' label='Test'><event name='conformance.ManualEvent'>"
                + "<setting name='message'>  left &amp; right &#38; &#x2603; <![CDATA[<raw>]]>  </setting>"
                + "<setting name='blank'/></event></configuration>";
        Configuration config = Configuration.create(new StringReader(xml));
        if (!"  left & right & \u2603 <raw>  ".equals(config.getSettings().get("conformance.ManualEvent#message"))
                || !"".equals(config.getSettings().get("conformance.ManualEvent#blank"))) {
            throw new AssertionError("JFR setting character data: " + config.getSettings());
        }

        // Trigger <clinit> of ManualEvent; @Registered(false) prevents auto-registration.
        ManualEvent pre = new ManualEvent();
        pre.note = "before";
        boolean beforeReg = isEventRegistered("conformance.ManualEvent");
        FlightRecorder.register(ManualEvent.class);
        boolean afterReg = isEventRegistered("conformance.ManualEvent");
        System.out.println("manualRegisteredBefore=" + beforeReg + " after=" + afterReg);

        List<AnnotationElement> eventAnnotations = Arrays.asList(
            new AnnotationElement(Name.class, "conformance.DynamicEvent"),
            new AnnotationElement(Label.class, "Dynamic Event"),
            new AnnotationElement(StackTrace.class, false)
        );
        List<ValueDescriptor> fields = Arrays.asList(
            new ValueDescriptor(String.class, "tag"),
            new ValueDescriptor(int.class, "count")
        );
        EventFactory factory = EventFactory.create(eventAnnotations, fields);

        Path memPath = Files.createTempFile("jfr-mem-", ".jfr");
        Path snapPath = Files.createTempFile("jfr-snap-", ".jfr");
        try {
            try (Recording recording = new Recording()) {
                recording.setName("memory-test");
                recording.setToDisk(false);
                recording.enable("conformance.ManualEvent");
                recording.enable("conformance.DynamicEvent");
                recording.start();

                ManualEvent me = new ManualEvent();
                me.note = "manual-payload";
                me.code = 77;
                me.commit();

                Event dyn = factory.newEvent();
                dyn.set(0, "dyn-tag-value");
                dyn.set(1, 99);
                dyn.commit();

                try (Recording snapshot = FlightRecorder.getFlightRecorder().takeSnapshot()) {
                    snapshot.dump(snapPath);
                }

                recording.dump(memPath);
                recording.stop();
            }

            printSummary("mem", RecordingFile.readAllEvents(memPath));
            printSummary("snap", RecordingFile.readAllEvents(snapPath));
        } finally {
            factory.unregister();
            FlightRecorder.unregister(ManualEvent.class);
            Files.deleteIfExists(memPath);
            Files.deleteIfExists(snapPath);
        }
    }

    private static boolean isEventRegistered(String name) {
        for (EventType type : FlightRecorder.getFlightRecorder().getEventTypes()) {
            if (name.equals(type.getName())) {
                return true;
            }
        }
        return false;
    }

    private static void printSummary(String label, List<RecordedEvent> events) {
        String manual = "none";
        String dynamic = "none";
        for (RecordedEvent ev : events) {
            String name = ev.getEventType().getName();
            if ("conformance.ManualEvent".equals(name)) {
                manual = ev.getString("note") + ":" + ev.getInt("code");
            } else if ("conformance.DynamicEvent".equals(name)) {
                dynamic = ev.getString("tag") + ":" + ev.getInt("count");
            }
        }
        System.out.println(label + " manual=" + manual + " dynamic=" + dynamic);
    }
}
