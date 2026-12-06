import java.nio.file.Files;
import java.nio.file.Path;
import java.util.concurrent.atomic.AtomicInteger;
import jdk.jfr.Configuration;
import jdk.jfr.Event;
import jdk.jfr.FlightRecorder;
import jdk.jfr.FlightRecorderListener;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import jdk.jfr.RecordingState;
import jdk.jfr.consumer.EventStream;

public class Test {
    @Name("conformance.SettingsProbe")
    static final class SettingsProbe extends Event {
        String tag;
        int seq;
    }

    public static void main(String[] args) throws Exception {
        Configuration defCfg = Configuration.getConfiguration("default");
        System.out.println("HAS_DEFAULT_CFG:" + (defCfg != null && !defCfg.getSettings().isEmpty()));

        AtomicInteger stateChanges = new AtomicInteger();
        FlightRecorderListener listener = new FlightRecorderListener() {
            @Override
            public void recordingStateChanged(Recording rec) {
                if ("conformance-settings-rec".equals(rec.getName())) {
                    stateChanges.incrementAndGet();
                }
            }
        };
        FlightRecorder.addListener(listener);
        Path dump = Files.createTempFile("conformance-jfr-settings-", ".jfr");
        try (Recording rec = new Recording()) {
            rec.setName("conformance-settings-rec");
            rec.enable(SettingsProbe.class).withoutThreshold();
            rec.start();
            for (int i = 0; i < 3; i++) {
                SettingsProbe ev = new SettingsProbe();
                ev.tag = "item-" + i;
                ev.seq = i;
                ev.commit();
            }
            rec.stop();
            rec.dump(dump);
            System.out.println("STATE:" + rec.getState() + "|LISTENER_GT_0:" + (stateChanges.get() >= 2));
        } finally {
            FlightRecorder.removeListener(listener);
        }

        AtomicInteger seen = new AtomicInteger();
        try (EventStream stream = EventStream.openFile(dump)) {
            stream.onEvent("conformance.SettingsProbe", e -> seen.incrementAndGet());
            stream.start();
        } finally {
            Files.deleteIfExists(dump);
        }
        System.out.println("STREAM_EVENTS:" + seen.get());
        if (RecordingState.CLOSED == null) {
            throw new AssertionError();
        }
    }
}
