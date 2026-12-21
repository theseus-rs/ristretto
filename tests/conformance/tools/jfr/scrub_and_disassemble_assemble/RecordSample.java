import java.io.OutputStream;
import java.nio.file.Files;
import java.nio.file.Path;
import jdk.jfr.Event;
import jdk.jfr.Name;
import jdk.jfr.Recording;

public class RecordSample {
    @Name("conformance.KeepEvent")
    static final class KeepEvent extends Event {
        String tag;
    }

    @Name("conformance.DropEvent")
    static final class DropEvent extends Event {
        String secret;
    }

    private static void dumpChunk(Path path, String keepTag, String dropSecret) throws Exception {
        try (Recording rec = new Recording()) {
            rec.enable(KeepEvent.class);
            rec.enable(DropEvent.class);
            rec.start();
            KeepEvent k = new KeepEvent();
            k.tag = keepTag;
            k.commit();
            DropEvent d = new DropEvent();
            d.secret = dropSecret;
            d.commit();
            rec.stop();
            rec.dump(path);
        }
    }

    public static void main(String[] args) throws Exception {
        Path out = Path.of(args[0]);
        Path chunk1 = out.resolveSibling("part1.jfr");
        Path chunk2 = out.resolveSibling("part2.jfr");
        dumpChunk(chunk1, "keep-me-1", "drop-me-1");
        dumpChunk(chunk2, "keep-me-2", "drop-me-2");
        try (OutputStream os = Files.newOutputStream(out)) {
            Files.copy(chunk1, os);
            Files.copy(chunk2, os);
        }
        Files.deleteIfExists(chunk1);
        Files.deleteIfExists(chunk2);
    }
}
