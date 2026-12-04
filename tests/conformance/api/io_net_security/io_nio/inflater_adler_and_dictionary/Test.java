import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.zip.Adler32;
import java.util.zip.Deflater;
import java.util.zip.Inflater;
import java.util.zip.ZipEntry;
import java.util.zip.ZipFile;
import java.util.zip.ZipOutputStream;

public class Test {
    private static int adler32(byte[] data) {
        Adler32 checksum = new Adler32();
        checksum.update(data);
        return (int) checksum.getValue();
    }

    private static byte[] compress(byte[] input, byte[] dict) {
        Deflater deflater = new Deflater();
        try {
            if (dict != null) {
                deflater.setDictionary(dict);
            }
            deflater.setInput(input);
            deflater.finish();
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[256];
            while (!deflater.finished()) {
                int n = deflater.deflate(buf);
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        } finally {
            deflater.end();
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] payload = "Hello, Adler-32 inflater checksum test payload!".getBytes(StandardCharsets.UTF_8);
        int expectedPayloadAdler = adler32(payload);

        // 1. Standard zlib stream: initial adler == 1, matches payload after inflate, resets to 1.
        Inflater inflater = new Inflater();
        try {
            System.out.println("initial.adler=" + inflater.getAdler());
            byte[] compressed = compress(payload, null);
            inflater.setInput(compressed);
            byte[] out = new byte[payload.length + 16];
            int n = inflater.inflate(out);
            System.out.println("plain.match=" + Arrays.equals(payload, Arrays.copyOf(out, n)));
            System.out.println("plain.adlerMatch=" + (inflater.getAdler() == expectedPayloadAdler));

            inflater.reset();
            System.out.println("reset.adler=" + inflater.getAdler());
            System.out.println("reset.needsDict=" + inflater.needsDictionary());

            // 2. Preset dictionary zlib stream: needsDictionary, dict Adler-32, wrong dict rejected,
            //    correct dict completes inflation and updates Adler-32 to payload.
            byte[] dict = "shared-preset-dictionary-words".getBytes(StandardCharsets.UTF_8);
            byte[] dictPayload = "shared-preset-dictionary-words plus trailing payload".getBytes(StandardCharsets.UTF_8);
            byte[] dictCompressed = compress(dictPayload, dict);

            inflater.setInput(dictCompressed);
            byte[] dictOut = new byte[dictPayload.length + 16];
            int firstRead = inflater.inflate(dictOut);
            System.out.println("dict.firstRead=" + firstRead);
            System.out.println("dict.needsDict=" + inflater.needsDictionary());
            System.out.println("dict.adlerMatch=" + (inflater.getAdler() == adler32(dict)));

            boolean wrongDictRejected = false;
            try {
                inflater.setDictionary("wrong-dictionary".getBytes(StandardCharsets.UTF_8));
            } catch (IllegalArgumentException e) {
                wrongDictRejected = true;
            }
            System.out.println("dict.wrongRejected=" + wrongDictRejected);

            inflater.setDictionary(dict);
            int secondRead = inflater.inflate(dictOut);
            System.out.println("dict.match=" + Arrays.equals(dictPayload, Arrays.copyOf(dictOut, secondRead)));
            System.out.println("dict.payloadAdlerMatch=" + (inflater.getAdler() == adler32(dictPayload)));
        } finally {
            inflater.end();
        }

        // 3. ZipFile creation and reading across JDK 8-25.
        File tmp = File.createTempFile("ristretto-zip-conformance-", ".zip");
        try {
            try (ZipOutputStream zos = new ZipOutputStream(new FileOutputStream(tmp))) {
                zos.setComment("zip-archive-comment");
                ZipEntry entry = new ZipEntry("hello.txt");
                zos.putNextEntry(entry);
                zos.write(payload);
                zos.closeEntry();
            }
            try (ZipFile zf = new ZipFile(tmp)) {
                System.out.println("zip.size=" + zf.size());
                System.out.println("zip.comment=" + zf.getComment());
                ZipEntry entry = zf.getEntry("hello.txt");
                ByteArrayOutputStream readOut = new ByteArrayOutputStream();
                try (InputStream in = zf.getInputStream(entry)) {
                    byte[] buf = new byte[128];
                    int r;
                    while ((r = in.read(buf)) != -1) {
                        readOut.write(buf, 0, r);
                    }
                }
                System.out.println("zip.entryMatch=" + Arrays.equals(payload, readOut.toByteArray()));
            }
        } finally {
            tmp.delete();
        }
    }
}
