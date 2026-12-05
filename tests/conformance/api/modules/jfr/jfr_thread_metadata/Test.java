import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashSet;
import java.util.Set;
import jdk.jfr.Event;
import jdk.jfr.Name;
import jdk.jfr.Recording;
import jdk.jfr.consumer.RecordedEvent;
import jdk.jfr.consumer.RecordedThread;
import jdk.jfr.consumer.RecordedThreadGroup;
import jdk.jfr.consumer.RecordingFile;

public class Test {
    @Name("conformance.ThreadMetadata")
    static class ThreadMetadata extends Event {
        long emitterId;
        Thread observer;
    }

    private static void emit(Thread observer) {
        ThreadMetadata event = new ThreadMetadata();
        event.emitterId = Thread.currentThread().threadId();
        event.observer = observer;
        event.commit();
    }

    public static void main(String[] args) throws Exception {
        Thread observer = Thread.currentThread();
        ThreadGroup parent = new ThreadGroup("recording-parent");
        ThreadGroup child = new ThreadGroup(parent, "recording-child");
        Thread platform = Thread.ofPlatform().group(child).name("recorded-platform")
                .unstarted(() -> emit(observer));
        Thread virtual = Thread.ofVirtual().name("recorded-virtual").unstarted(() -> emit(observer));
        Path file = Files.createTempFile("thread-metadata", ".jfr");
        try {
            try (Recording recording = new Recording()) {
                recording.enable(ThreadMetadata.class).withStackTrace();
                recording.start();
                platform.start();
                platform.join();
                virtual.start();
                virtual.join();
                recording.stop();
                recording.dump(file);
            }
            Set<Long> seen = new HashSet<>();
            for (RecordedEvent event : RecordingFile.readAllEvents(file)) {
                if (!event.getEventType().getName().equals("conformance.ThreadMetadata")) continue;
                RecordedThread emitter = event.getThread();
                RecordedThread other = event.getThread("observer");
                long id = event.getLong("emitterId");
                Thread expected = id == platform.threadId() ? platform : virtual;
                if (id != expected.threadId() || id != emitter.getJavaThreadId() || !seen.add(id)
                        || !expected.getName().equals(emitter.getJavaName())
                        || expected.isVirtual() != emitter.isVirtual()
                        || other.getJavaThreadId() != observer.threadId()
                        || !observer.getName().equals(other.getJavaName()) || other.isVirtual()) {
                    throw new AssertionError("incorrect JFR thread metadata for " + expected.getName()
                            + " (id=" + emitter.getJavaThreadId() + ", name=" + emitter.getJavaName()
                            + ", virtual=" + emitter.isVirtual() + ")");
                }
                if (!expected.isVirtual()) {
                    RecordedThreadGroup group = emitter.getThreadGroup();
                    if (group == null || !child.getName().equals(group.getName())
                            || group.getParent() == null || !parent.getName().equals(group.getParent().getName())) {
                        throw new AssertionError("incorrect platform thread group hierarchy");
                    }
                }
                if (event.getStackTrace() == null || event.getStackTrace().getFrames().stream()
                        .noneMatch(frame -> frame.getMethod().getName().equals("emit")
                                && frame.getMethod().getType().getName().equals("Test"))) {
                    throw new AssertionError("missing emitter frame for " + expected.getName());
                }
            }
            if (seen.size() != 2) throw new AssertionError("recorded " + seen.size() + " threads");
            System.out.println("JFR_THREAD_METADATA_OK");
        } finally {
            Files.deleteIfExists(file);
        }
    }
}
