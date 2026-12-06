import java.io.File;
import java.nio.file.Files;
import java.nio.file.Path;

public class Test {
    public static void main(String[] args) throws Exception {
        Path dir = Files.createTempDirectory("ristretto-ro-");
        try {
            File missing = dir.resolve("does_not_exist.txt").toFile();
            boolean res = missing.setReadOnly();
            System.out.println("MISSING_SET_RO:" + res);
        } finally {
            Files.deleteIfExists(dir);
        }
    }
}
