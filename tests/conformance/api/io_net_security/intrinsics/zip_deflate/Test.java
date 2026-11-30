import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.zip.*;
public class Test {
    public static void main(String[] args) throws Exception {
        byte[] payload = "ristretto-zip-conformance-payload-1234567890".getBytes(StandardCharsets.UTF_8);
        CRC32 crc = new CRC32(); crc.update(payload);
        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (ZipOutputStream zos = new ZipOutputStream(baos)) {
            zos.putNextEntry(new ZipEntry("a.txt"));
            zos.write(payload);
            zos.closeEntry();
        }
        try (ZipInputStream zis = new ZipInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            ZipEntry e = zis.getNextEntry();
            if (e == null || !"a.txt".equals(e.getName())) throw new AssertionError("entry");
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[64]; int n;
            while ((n = zis.read(buf)) != -1) out.write(buf, 0, n);
            CRC32 crc2 = new CRC32(); crc2.update(out.toByteArray());
            if (crc.getValue() != crc2.getValue()) throw new AssertionError("crc mismatch");
        }
        System.out.println("API.STDLIB.ZIP_DEFLATE passed");
    }
}
