import java.io.*;
import java.nio.charset.StandardCharsets;
public class Test {
    public static void main(String[] args) throws Exception {
        File f = File.createTempFile("ristretto-io-", ".tmp");
        try {
            try (FileOutputStream fos = new FileOutputStream(f)) {
                fos.write("hello-io".getBytes(StandardCharsets.UTF_8));
            }
            try (RandomAccessFile raf = new RandomAccessFile(f, "rw")) {
                raf.seek(6);
                raf.write("IO".getBytes(StandardCharsets.UTF_8));
            }
            byte[] buf = new byte[(int) f.length()];
            try (FileInputStream fis = new FileInputStream(f)) {
                if (fis.read(buf) != buf.length) throw new AssertionError("short read");
            }
            if (!"hello-IO".equals(new String(buf, StandardCharsets.UTF_8))) throw new AssertionError("content");
        } finally { f.delete(); }
        System.out.println("API.STDLIB.IO_FILE_STREAMS passed");
    }
}
