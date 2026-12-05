import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import jdk.jfr.Event;
import jdk.jfr.Name;
import jdk.jfr.StackTrace;
import jdk.jfr.consumer.RecordingStream;

public class Test {

    @Name("conformance.StreamEvent")
    @StackTrace(false)
    static class StreamEvent extends Event {
        int id;
        String payload;
    }

    public static void main(String[] args) throws Exception {
        CountDownLatch latch = new CountDownLatch(3);
        List<String> received = Collections.synchronizedList(new ArrayList<>());

        try (RecordingStream rs = new RecordingStream()) {
            rs.enable("conformance.StreamEvent");
            rs.onEvent("conformance.StreamEvent", ev -> {
                received.add(ev.getInt("id") + ":" + ev.getString("payload"));
                latch.countDown();
            });
            rs.startAsync();

            for (int i = 1; i <= 3; i++) {
                StreamEvent ev = new StreamEvent();
                ev.id = i;
                ev.payload = "stream-msg-" + i;
                ev.commit();
            }

            boolean completed = latch.await(60, TimeUnit.SECONDS);
            rs.close();
            System.out.println("completed=" + completed);
            System.out.println("count=" + received.size());
            Collections.sort(received);
            for (String item : received) {
                System.out.println("item=" + item);
            }
        }
    }
}
