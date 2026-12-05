import java.nio.ByteBuffer;
import java.nio.channels.SeekableByteChannel;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.SecureDirectoryStream;
import java.nio.file.StandardOpenOption;
import java.nio.file.attribute.BasicFileAttributeView;
import java.nio.file.attribute.BasicFileAttributes;
import java.nio.file.attribute.FileTime;
import java.util.Arrays;
import java.util.EnumSet;

public class Test {
    private static void setTimes(BasicFileAttributeView view, String label) throws Exception {
        FileTime created = FileTime.fromMillis(1_602_000_000_000L);
        FileTime modified = FileTime.fromMillis(1_606_000_000_000L);
        FileTime accessed = FileTime.fromMillis(1_608_000_000_000L);
        view.setTimes(modified, accessed, created);
        BasicFileAttributes attrs = view.readAttributes();
        System.out.println(label + " times " + attrs.lastModifiedTime().equals(modified) + " "
                + attrs.lastAccessTime().equals(accessed) + " " + attrs.creationTime().equals(created));
    }

    public static void main(String[] args) throws Exception {
        Path root = Files.createTempDirectory("ristretto-directory-stream");
        Path folder = Paths.get("child");
        Path source = Paths.get("data.bin");
        Path target = Paths.get("renamed.bin");
        Path child = Files.createDirectory(root.resolve(folder));
        try (DirectoryStream<Path> stream = Files.newDirectoryStream(root)) {
            setTimes(Files.getFileAttributeView(child, BasicFileAttributeView.class), "path");
            if (!(stream instanceof SecureDirectoryStream)) {
                System.out.println("provider uses ordinary directory streams");
                return;
            }
            SecureDirectoryStream<Path> parent = (SecureDirectoryStream<Path>) stream;
            try (SecureDirectoryStream<Path> nested = parent.newDirectoryStream(folder)) {
                try (SeekableByteChannel file = nested.newByteChannel(source,
                        EnumSet.of(StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE))) {
                    file.write(ByteBuffer.wrap(new byte[] {4, 9, 16, 25}));
                }
                nested.move(source, parent, target);
                BasicFileAttributeView view = parent.getFileAttributeView(target, BasicFileAttributeView.class);
                System.out.println("moved size " + view.readAttributes().size());
                setTimes(view, "relative file");
                try (SeekableByteChannel file = parent.newByteChannel(target, EnumSet.of(StandardOpenOption.READ))) {
                    ByteBuffer bytes = ByteBuffer.allocate(4);
                    while (bytes.hasRemaining() && file.read(bytes) != -1) {}
                    System.out.println("contents " + Arrays.toString(bytes.array()));
                }
                try {
                    nested.deleteFile(source);
                    throw new AssertionError("moved source still exists");
                } catch (NoSuchFileException expected) {
                    System.out.println("source absent");
                }
            }
            parent.deleteFile(target);
            parent.deleteDirectory(folder);
            System.out.println("removed " + (!Files.exists(child) && !Files.exists(root.resolve(target))));
        } finally {
            Files.deleteIfExists(child.resolve(source));
            Files.deleteIfExists(root.resolve(target));
            Files.deleteIfExists(child);
            Files.deleteIfExists(root);
        }
    }
}
