import java.io.IOException;
import java.nio.file.AccessMode;
import java.nio.file.FileAlreadyExistsException;
import java.nio.file.Files;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.spi.FileSystemProvider;

public class Test {
    public static void main(String[] args) throws Exception {
        Path root = Files.createTempDirectory("ristretto-nio-dirs-");
        Path missing = root.resolve("does-not-exist");
        Path nested = root.resolve("a").resolve("b").resolve("c").resolve("d");
        Path regularFile = root.resolve("file.txt");
        try {
            FileSystemProvider provider = root.getFileSystem().provider();
            try {
                provider.checkAccess(missing);
                throw new AssertionError("expected NoSuchFileException for missing path");
            } catch (NoSuchFileException expected) {
                // Expected specifically as NoSuchFileException, not generic FileSystemException.
            }
            if (Files.exists(missing) || !Files.notExists(missing)) {
                throw new AssertionError("missing path existence flags incorrect");
            }

            Path created = Files.createDirectories(nested);
            if (!Files.isDirectory(created)) {
                throw new AssertionError("nested directory was not created");
            }
            Path idempotent = Files.createDirectories(nested);
            if (!Files.isDirectory(idempotent)) {
                throw new AssertionError("second createDirectories call failed");
            }

            provider.checkAccess(nested);
            provider.checkAccess(nested, AccessMode.READ, AccessMode.WRITE);

            Files.write(regularFile, new byte[] {1, 2, 3});
            try {
                Files.createDirectories(regularFile);
                throw new AssertionError("expected FileAlreadyExistsException for regular file");
            } catch (FileAlreadyExistsException expected) {
                // Expected when target exists and is not a directory.
            }
        } finally {
            deleteQuietly(regularFile);
            deleteQuietly(nested);
            deleteQuietly(nested.getParent());
            deleteQuietly(nested.getParent().getParent());
            deleteQuietly(nested.getParent().getParent().getParent());
            deleteQuietly(root);
        }
        System.out.println("API.STDLIB.NIO_FILES_DIRECTORIES_ACCESS passed");
    }

    private static void deleteQuietly(Path path) {
        if (path != null) {
            try {
                Files.deleteIfExists(path);
            } catch (IOException ignored) {
                // Best-effort cleanup.
            }
        }
    }
}
