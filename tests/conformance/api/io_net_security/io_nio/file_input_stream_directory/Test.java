import java.io.File;
import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.nio.file.Files;
import java.nio.file.Path;

public class Test {
    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("ristretto-fis-dir-");
        try {
            File f = dir.toFile();
            try (FileInputStream fis = new FileInputStream(f)) {
                System.out.println("OPEN_DIR:UNEXPECTED_OK");
            } catch (FileNotFoundException e) {
                System.out.println("OPEN_DIR:FNFE");
            } catch (Throwable t) {
                System.out.println("OPEN_DIR:" + t.getClass().getName());
            }
        } finally {
            Files.deleteIfExists(dir);
        }
    }
}
