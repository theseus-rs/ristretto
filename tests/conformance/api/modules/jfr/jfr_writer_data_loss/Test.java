import java.lang.reflect.Method;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import jdk.jfr.Recording;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordingFile;

public class Test {
    public static void main(String[] args) throws Exception {
        Method emit = Class.forName("jdk.jfr.internal.JVM").getMethod("emitDataLoss", long.class);
        Path file = Files.createTempFile("writer-data-loss", ".jfr");
        try (Recording recording = new Recording()) {
            recording.enable("jdk.DataLoss");
            recording.start();
            emit.invoke(null, 117L);
            emit.invoke(null, 456L);
            recording.disable("jdk.DataLoss");
            emit.invoke(null, 89L);
            recording.enable("jdk.DataLoss");
            emit.invoke(null, 70000L);
            recording.stop();
            recording.dump(file);

            List<Long> amounts = new ArrayList<>();
            for (RecordedEvent event : RecordingFile.readAllEvents(file)) {
                if (event.getEventType().getName().equals("jdk.DataLoss")) {
                    amounts.add(event.getLong("amount"));
                    if (event.getLong("total") != Long.MIN_VALUE) {
                        throw new AssertionError("unexpected writer loss total: " + event);
                    }
                }
            }
            if (!amounts.equals(Arrays.asList(117L, 456L, 70000L))) {
                throw new AssertionError("enabled writer loss amounts: " + amounts);
            }
            System.out.println("writer data loss amounts passed");
        } finally {
            Files.deleteIfExists(file);
        }
    }
}
