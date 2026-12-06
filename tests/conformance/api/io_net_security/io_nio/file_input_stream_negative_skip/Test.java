import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;

public class Test {
    public static void main(String[] args) throws Exception {
        File tmp = File.createTempFile("ristretto-neg-skip-", ".bin");
        tmp.deleteOnExit();
        try (FileOutputStream fos = new FileOutputStream(tmp)) {
            fos.write(new byte[] {10, 20, 30, 40, 50, 60, 70, 80});
        }
        try (FileInputStream fis = new FileInputStream(tmp)) {
            long fwd = fis.skip(6);
            int b6 = fis.read(); // 70
            long back = fis.skip(-4); // rewinds to index 3 (40)
            int b3 = fis.read(); // 40
            System.out.println("FWD:" + fwd + "|B6:" + b6 + "|BACK:" + back + "|B3:" + b3);
        }
    }
}
