import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.*;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.BasicFileAttributeView;
import java.nio.file.attribute.FileTime;
import java.nio.file.attribute.PosixFileAttributeView;
import java.util.*;
import java.util.stream.Stream;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        Path p = Paths.get("a", "b", "..", "c", ".", "d.txt").normalize();
        Checks.assertEquals(p.getFileName().toString(), "d.txt", "normalize filename");
        Checks.assertEquals(p.getNameCount(), 3, "a/c/d.txt has 3 elements");
        Path rel = Paths.get("a").relativize(p);
        Checks.assertEquals(rel.getNameCount(), 2, "relativize c/d.txt");

        Path tmpDir = Files.createTempDirectory("ristretto-nio-test");
        try {
            Path sub = Files.createDirectories(tmpDir.resolve("sub"));
            Path f1 = sub.resolve("one.txt");
            Path f2 = sub.resolve("two.txt");
            Files.write(f1, Arrays.asList("alpha", "beta"), StandardCharsets.UTF_8);
            Checks.assertEquals(Files.readAllLines(f1, StandardCharsets.UTF_8).toString(), "[alpha, beta]", "readAllLines");

            Files.copy(f1, f2, StandardCopyOption.REPLACE_EXISTING);
            FileTime modified = FileTime.fromMillis(1_603_000_000_000L);
            Files.setLastModifiedTime(f1, modified);
            Files.copy(f1, f2, StandardCopyOption.COPY_ATTRIBUTES, StandardCopyOption.REPLACE_EXISTING);
            Checks.assertEquals(modified, Files.getLastModifiedTime(f2), "copy preserves timestamp");
            Checks.assertTrue(Arrays.equals(Files.readAllBytes(f1), Files.readAllBytes(f2)), "copy preserves bytes");
            FileStore store = Files.getFileStore(f2);
            Checks.assertTrue(store.equals(Files.getFileStore(sub)), "file and parent share a store");
            Checks.assertTrue(store.supportsFileAttributeView(BasicFileAttributeView.class), "basic attributes");
            Checks.assertTrue(store.getTotalSpace() > 0 && store.getUsableSpace() > 0
                    && store.getUnallocatedSpace() > 0, "writable store has space");
            System.out.println("posix view " + store.supportsFileAttributeView(PosixFileAttributeView.class)
                    + "/" + store.supportsFileAttributeView("posix"));
            BasicFileAttributes attrs = Files.readAttributes(f2, BasicFileAttributes.class);
            Checks.assertTrue(attrs.isRegularFile() && attrs.size() > 0, "BasicFileAttributes");

            Path moved = tmpDir.resolve("moved.txt");
            Files.move(f2, moved, StandardCopyOption.REPLACE_EXISTING);
            Checks.assertFalse(Files.exists(f2), "moved source gone");
            Checks.assertTrue(Files.exists(moved), "moved target exists");

            long regularFiles;
            try (Stream<Path> walk = Files.walk(tmpDir)) {
                regularFiles = walk.filter(Files::isRegularFile).count();
            }
            Checks.assertEquals(regularFiles, 2L, "Files.walk regular file count");
        } finally {
            // Clean up recursively
            try (Stream<Path> walk = Files.walk(tmpDir)) {
                List<Path> all = new ArrayList<Path>();
                walk.forEach(all::add);
                Collections.reverse(all);
                for (Path entry : all) {
                    Files.deleteIfExists(entry);
                }
            }
        }
        System.out.println("API.IONIO.FILES_PATHS_WALK passed");
    }
}
