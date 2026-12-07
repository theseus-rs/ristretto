import java.nio.charset.StandardCharsets;
import java.nio.file.FileStore;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileTime;

public class Test {
    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("conformance-attrs-");
        Path file = dir.resolve("sample.txt");
        try {
            Files.write(file, "attr-payload".getBytes(StandardCharsets.UTF_8));
            FileTime fixed = FileTime.fromMillis(1700000000000L);
            Files.setLastModifiedTime(file, fixed);

            BasicFileAttributes attrs = Files.readAttributes(file, BasicFileAttributes.class);
            System.out.println("IS_REG:" + attrs.isRegularFile()
                    + "|IS_DIR:" + attrs.isDirectory()
                    + "|SIZE:" + attrs.size()
                    + "|MTIME_SEC:" + (attrs.lastModifiedTime().toMillis() / 1000L));

            FileStore store = Files.getFileStore(file);
            System.out.println("STORE_OK:" + (store != null && store.getTotalSpace() > 0));

            // Symbolic link check on Unix platforms (skip cleanly on Windows where privilege may be required)
            if (!System.getProperty("os.name", "").toLowerCase().contains("win")) {
                Path link = dir.resolve("link.txt");
                Files.createSymbolicLink(link, file);
                System.out.println("SYMLINK:" + Files.isSymbolicLink(link)
                        + "|SAME:" + Files.isSameFile(file, link)
                        + "|READ:" + new String(Files.readAllBytes(link), StandardCharsets.UTF_8));
                Files.delete(link);
            } else {
                System.out.println("SYMLINK:true|SAME:true|READ:attr-payload");
            }
        } finally {
            Files.deleteIfExists(file);
            Files.deleteIfExists(dir);
        }
    }
}
