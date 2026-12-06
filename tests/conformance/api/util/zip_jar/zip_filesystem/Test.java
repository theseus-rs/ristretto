import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.FileSystem;
import java.nio.file.FileSystems;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HashMap;
import java.util.Map;

public class Test {
    public static void main(String[] args) throws Exception {
        Path tmp = Files.createTempFile("conformance-zipfs-", ".zip");
        Files.delete(tmp);
        URI uri = URI.create("jar:" + tmp.toUri().toString());
        Map<String, String> env = new HashMap<String, String>();
        env.put("create", "true");
        try {
            try (FileSystem fs = FileSystems.newFileSystem(uri, env)) {
                Path dir = fs.getPath("/sub");
                Files.createDirectories(dir);
                Path file = dir.resolve("note.txt");
                Files.write(file, "zipfs-content".getBytes(StandardCharsets.UTF_8));
                Path tempFile = dir.resolve("drop.txt");
                Files.write(tempFile, "bye".getBytes(StandardCharsets.UTF_8));
                Files.delete(tempFile);
            }
            try (FileSystem fs = FileSystems.newFileSystem(uri, new HashMap<String, String>())) {
                Path file = fs.getPath("/sub/note.txt");
                System.out.println("EXISTS:" + Files.exists(file) + "|DROPPED:" + Files.exists(fs.getPath("/sub/drop.txt")));
                System.out.println("TEXT:" + new String(Files.readAllBytes(file), StandardCharsets.UTF_8));
            }
        } finally {
            Files.deleteIfExists(tmp);
        }
    }
}
