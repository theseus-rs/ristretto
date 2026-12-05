import java.io.*;
import java.nio.charset.StandardCharsets;
public class Test {
    private static void checkResize(File file) throws Exception {
        try (RandomAccessFile raf = new RandomAccessFile(file, "rw")) {
            raf.seek(7);
            raf.setLength(4);
            if (raf.length() != 4 || raf.getFilePointer() != 4 || raf.getChannel().position() != 4) {
                throw new AssertionError("truncate did not clamp the shared file position");
            }
            raf.seek(2);
            raf.setLength(9);
            if (raf.length() != 9 || raf.getFilePointer() != 2) throw new AssertionError("extend moved cursor");
            raf.write(new byte[] {0, 81, 82, 0}, 1, 2);
            raf.getFD().sync();
            raf.seek(0);
            byte[] prefix = new byte[4];
            raf.readFully(prefix);
            if (!java.util.Arrays.equals(prefix, new byte[] {'h', 'e', 'Q', 'R'})) {
                throw new AssertionError("wrong data after resize and partial write");
            }
            try {
                raf.setLength(-1);
                throw new AssertionError("accepted negative length");
            } catch (IOException expected) {
                if (raf.length() != 9 || raf.getFilePointer() != 4) throw new AssertionError("failed resize changed file");
            }
            raf.seek(19);
            raf.setLength(12);
            if (raf.getFilePointer() != 12) throw new AssertionError("extending below current cursor");
        }
        try (RandomAccessFile readOnly = new RandomAccessFile(file, "r")) {
            try {
                readOnly.setLength(2);
                throw new AssertionError("read-only resize succeeded");
            } catch (IOException expected) {
                if (readOnly.length() != 12) throw new AssertionError("read-only resize changed file length");
                readOnly.seek(2);
                if (readOnly.read() != 'Q') throw new AssertionError("read-only resize changed file content");
            }
        }
    }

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
            checkResize(f);
        } finally { f.delete(); }
        System.out.println("API.STDLIB.IO_FILE_STREAMS passed");
    }
}
