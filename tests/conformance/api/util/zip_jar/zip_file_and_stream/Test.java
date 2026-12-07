import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.zip.CRC32;
import java.util.zip.ZipEntry;
import java.util.zip.ZipException;
import java.util.zip.ZipFile;
import java.util.zip.ZipInputStream;
import java.util.zip.ZipOutputStream;

public class Test {
    private static byte[] readAll(InputStream in) throws Exception {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[256];
        int n;
        while ((n = in.read(buf)) != -1) {
            out.write(buf, 0, n);
        }
        return out.toByteArray();
    }

    public static void main(String[] args) throws Exception {
        File tmp = Files.createTempFile("conformance-zip-", ".zip").toFile();
        try {
            byte[] payload1 = "hello deflated world".getBytes(StandardCharsets.UTF_8);
            byte[] payload2 = "stored-raw-bytes-12345".getBytes(StandardCharsets.UTF_8);
            CRC32 crc = new CRC32();
            crc.update(payload2);

            try (ZipOutputStream zos = new ZipOutputStream(new FileOutputStream(tmp), StandardCharsets.UTF_8)) {
                zos.setComment("archive-comment");

                ZipEntry dir = new ZipEntry("dir/");
                zos.putNextEntry(dir);
                zos.closeEntry();

                ZipEntry e1 = new ZipEntry("dir/caf\u00E9.txt");
                e1.setComment("utf8-entry");
                zos.putNextEntry(e1);
                zos.write(payload1);
                zos.closeEntry();

                ZipEntry e2 = new ZipEntry("stored.bin");
                e2.setMethod(ZipEntry.STORED);
                e2.setSize(payload2.length);
                e2.setCompressedSize(payload2.length);
                e2.setCrc(crc.getValue());
                zos.putNextEntry(e2);
                zos.write(payload2);
                zos.closeEntry();
            }

            try (ZipFile zf = new ZipFile(tmp, StandardCharsets.UTF_8)) {
                System.out.println("COMMENT:" + zf.getComment() + "|SIZE:" + zf.size());
                ZipEntry z1 = zf.getEntry("dir/caf\u00E9.txt");
                ZipEntry z2 = zf.getEntry("stored.bin");
                System.out.println("E1:" + new String(readAll(zf.getInputStream(z1)), StandardCharsets.UTF_8) + "|" + z1.getComment());
                System.out.println("E2:" + new String(readAll(zf.getInputStream(z2)), StandardCharsets.UTF_8) + "|METHOD:" + z2.getMethod());
            }

            // Corrupt a stored byte in memory and ensure ZipInputStream rejects CRC mismatch.
            byte[] raw = Files.readAllBytes(tmp.toPath());
            String asLatin = new String(raw, StandardCharsets.ISO_8859_1);
            int idx = asLatin.indexOf("stored-raw-bytes");
            raw[idx] ^= 0x01;
            try (ZipInputStream zis = new ZipInputStream(new ByteArrayInputStream(raw), StandardCharsets.UTF_8)) {
                ZipEntry ze;
                while ((ze = zis.getNextEntry()) != null) {
                    readAll(zis);
                }
                System.out.println("CORRUPT:UNEXPECTED_OK");
            } catch (ZipException e) {
                System.out.println("CORRUPT:ZipException");
            }
        } finally {
            tmp.delete();
        }
    }
}
