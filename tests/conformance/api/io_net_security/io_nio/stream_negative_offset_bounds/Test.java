import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.RandomAccessFile;

public class Test {
    private static String check(Runnable r) {
        try {
            r.run();
            return "OK";
        } catch (Throwable t) {
            return (t instanceof IndexOutOfBoundsException) ? "IOOBE" : t.getClass().getName();
        }
    }

    public static void main(String[] args) throws Exception {
        File tmp = File.createTempFile("ristretto-bounds-", ".bin");
        tmp.deleteOnExit();
        byte[] data = new byte[] {1, 2, 3, 4, 5, 6, 7, 8};

        try (FileOutputStream fos = new FileOutputStream(tmp)) {
            fos.write(data);
            System.out.println("FOS_NEG_OFF:" + check(() -> {
                try { fos.write(data, -1, 2); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("FOS_NEG_LEN:" + check(() -> {
                try { fos.write(data, 0, -1); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("FOS_OVER:" + check(() -> {
                try { fos.write(data, 6, 4); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
        }

        try (FileInputStream fis = new FileInputStream(tmp)) {
            byte[] buf = new byte[8];
            System.out.println("FIS_NEG_OFF:" + check(() -> {
                try { fis.read(buf, -1, 2); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("FIS_NEG_LEN:" + check(() -> {
                try { fis.read(buf, 0, -1); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("FIS_OVER:" + check(() -> {
                try { fis.read(buf, 6, 4); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
        }

        try (RandomAccessFile raf = new RandomAccessFile(tmp, "rw")) {
            byte[] buf = new byte[8];
            System.out.println("RAF_READ_NEG_OFF:" + check(() -> {
                try { raf.read(buf, -1, 2); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("RAF_READ_NEG_LEN:" + check(() -> {
                try { raf.read(buf, 0, -1); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("RAF_WRITE_NEG_OFF:" + check(() -> {
                try { raf.write(buf, -1, 2); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
            System.out.println("RAF_WRITE_NEG_LEN:" + check(() -> {
                try { raf.write(buf, 0, -1); } catch (java.io.IOException e) { throw new RuntimeException(e); }
            }));
        }
    }
}
