import java.io.BufferedReader;
import java.io.File;
import java.io.InputStreamReader;
import java.nio.channels.AsynchronousFileChannel;
import java.nio.channels.FileChannel;
import java.nio.channels.FileLock;
import java.nio.channels.OverlappingFileLockException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.nio.file.StandardOpenOption;
import java.util.concurrent.Future;
import java.util.concurrent.TimeUnit;
import support.Checks;

public class Test {
    private static void hold(Path path) throws Exception {
        try (FileChannel channel = FileChannel.open(path, StandardOpenOption.WRITE);
             FileLock held = channel.lock(3, 6, false)) {
            System.out.println("locked");
            System.out.flush();
            System.in.read();
        }
    }

    public static void main(String[] args) throws Exception {
        if (args.length != 0) {
            hold(Paths.get(args[0]));
            return;
        }
        Path path = Files.createTempFile("channel-lock", ".bin");
        try {
            String binary = System.getProperty("os.name").startsWith("Windows") ? "java.exe" : "java";
            String java = Paths.get(System.getProperty("java.home"), "bin", binary).toString();
            String classes = new File(Test.class.getResource("Test.class").toURI()).getParent();
            Process peer = new ProcessBuilder(java, "-cp", classes, "Test", path.toString())
                    .redirectErrorStream(true).start();
            try (BufferedReader signal = new BufferedReader(new InputStreamReader(peer.getInputStream(), StandardCharsets.UTF_8));
                 AsynchronousFileChannel channel = AsynchronousFileChannel.open(path, StandardOpenOption.READ, StandardOpenOption.WRITE)) {
                Checks.assertEquals("locked", signal.readLine(), "peer acquired the range");
                Checks.assertTrue(channel.tryLock(4, 1, false) == null, "external overlap returns null");
                try (FileLock disjoint = channel.tryLock(20, 2, false)) {
                    Checks.assertTrue(disjoint != null && disjoint.isValid(), "independent range");
                    Checks.assertTrue(disjoint.overlaps(21, 1) && !disjoint.overlaps(22, 1), "half-open ranges");
                    try {
                        channel.tryLock(20, 1, false);
                        throw new AssertionError("accepted overlapping in-process lock");
                    } catch (OverlappingFileLockException expected) {
                        Checks.assertTrue(disjoint.isValid(), "rejection preserves held lock");
                    }
                }
                Future<FileLock> pending = channel.lock(3, 6, false);
                peer.getOutputStream().close();
                Checks.assertTrue(peer.waitFor(30, TimeUnit.SECONDS) && peer.exitValue() == 0, "peer released range");
                FileLock acquired = pending.get(30, TimeUnit.SECONDS);
                try {
                    Checks.assertTrue(acquired.position() == 3 && acquired.size() == 6 && !acquired.isShared(), "acquired range");
                } finally { acquired.release(); }
                Checks.assertTrue(!acquired.isValid(), "release invalidates lock");
            } finally {
                peer.getOutputStream().close();
                peer.destroy();
            }
        } finally { Files.deleteIfExists(path); }
        System.out.println("file lock interoperability passed");
    }
}
