import java.nio.charset.StandardCharsets;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardWatchEventKinds;
import java.nio.file.WatchEvent;
import java.nio.file.WatchKey;
import java.nio.file.WatchService;
import java.util.HashSet;
import java.util.Set;
import java.util.concurrent.TimeUnit;

public class Test {
    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("conformance-watch-");
        try (WatchService ws = FileSystems.getDefault().newWatchService()) {
            dir.register(ws,
                    StandardWatchEventKinds.ENTRY_CREATE,
                    StandardWatchEventKinds.ENTRY_MODIFY,
                    StandardWatchEventKinds.ENTRY_DELETE);
            Path target = dir.resolve("watched.txt");
            Files.write(target, "one".getBytes(StandardCharsets.UTF_8));
            Files.write(target, "two-longer".getBytes(StandardCharsets.UTF_8));
            Files.delete(target);

            Set<String> seen = new HashSet<String>();
            long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(5);
            while (System.nanoTime() < deadline && !(seen.contains("ENTRY_CREATE") && seen.contains("ENTRY_DELETE"))) {
                WatchKey key = ws.poll(200, TimeUnit.MILLISECONDS);
                if (key == null) {
                    continue;
                }
                for (WatchEvent<?> ev : key.pollEvents()) {
                    if ("watched.txt".equals(String.valueOf(ev.context()))) {
                        seen.add(ev.kind().name());
                    }
                }
                key.reset();
            }
            System.out.println("CREATE:" + seen.contains("ENTRY_CREATE") + "|DELETE:" + seen.contains("ENTRY_DELETE"));
        } finally {
            Files.deleteIfExists(dir.resolve("watched.txt"));
            Files.deleteIfExists(dir);
        }
    }
}
