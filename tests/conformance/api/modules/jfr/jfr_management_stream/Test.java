import java.io.OutputStream;
import java.lang.management.ManagementFactory;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import jdk.jfr.Event;
import jdk.jfr.Name;
import jdk.jfr.StackTrace;
import jdk.jfr.consumer.RecordingFile;
import jdk.management.jfr.FlightRecorderMXBean;
import jdk.management.jfr.RecordingInfo;
import support.Checks;

public class Test {
    @Name("conformance.Managed")
    @StackTrace(false)
    static class Marker extends Event {
        int sequence;
        static void emit(int value) {
            Marker event = new Marker();
            event.sequence = value;
            event.commit();
        }
    }

    static RecordingInfo info(FlightRecorderMXBean bean, long id) {
        return bean.getRecordings().stream().filter(r -> r.getId() == id).findFirst().orElseThrow();
    }

    static List<Integer> readMarkers(FlightRecorderMXBean bean, long id) throws Exception {
        Path path = Files.createTempFile("managed-recording", ".jfr");
        try {
            long stream = bean.openStream(id, Map.of("blockSize", "4096"));
            try (OutputStream output = Files.newOutputStream(path)) {
                int blocks = 0;
                for (byte[] bytes; (bytes = bean.readStream(stream)) != null; ) {
                    Checks.assertTrue(bytes.length > 0 && bytes.length <= 4096, "bounded stream block");
                    output.write(bytes);
                    blocks++;
                }
                Checks.assertTrue(blocks > 1, "recording spans multiple blocks");
            } finally { bean.closeStream(stream); }
            List<Integer> markers = new ArrayList<>();
            for (var event : RecordingFile.readAllEvents(path)) {
                if (event.getEventType().getName().equals("conformance.Managed")) markers.add(event.getInt("sequence"));
            }
            return markers;
        } finally { Files.deleteIfExists(path); }
    }

    public static void main(String[] args) throws Exception {
        FlightRecorderMXBean bean = ManagementFactory.getPlatformMXBean(FlightRecorderMXBean.class);
        long id = bean.newRecording();
        try {
            bean.setRecordingOptions(id, Map.of("name", "managed stream", "disk", "true"));
            bean.setRecordingSettings(id, Map.of("conformance.Managed#enabled", "true"));
            Checks.assertEquals("managed stream", bean.getRecordingOptions(id).get("name"), "recording name");
            Checks.assertEquals("true", bean.getRecordingSettings(id).get("conformance.Managed#enabled"), "event enabled");
            bean.startRecording(id);
            Marker.emit(11);
            long copy = bean.cloneRecording(id, true);
            try {
                Checks.assertEquals("STOPPED", info(bean, copy).getState(), "stopped snapshot");
                Checks.assertEquals("RUNNING", info(bean, id).getState(), "source still runs");
                Marker.emit(22);
                Checks.assertTrue(bean.stopRecording(id), "source stopped");
                Checks.assertEquals(List.of(11), readMarkers(bean, copy), "snapshot excludes later event");
                Checks.assertEquals(List.of(11, 22), readMarkers(bean, id), "source includes both events");
            } finally { bean.closeRecording(copy); }
        } finally { bean.closeRecording(id); }
        Checks.assertFalse(bean.getRecordings().stream().anyMatch(r -> r.getId() == id), "closed recording removed");
        System.out.println("API.MODULES.JFR_MANAGEMENT_STREAM passed");
    }
}
