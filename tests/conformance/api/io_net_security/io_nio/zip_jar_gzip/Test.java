import java.io.*;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
import java.util.jar.*;
import java.util.zip.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        byte[] payload = "Ristretto compression conformance payload repeated repeated repeated 1234567890!".getBytes(StandardCharsets.UTF_8);

        // GZIP round-trip
        ByteArrayOutputStream gzOut = new ByteArrayOutputStream();
        try (GZIPOutputStream gzos = new GZIPOutputStream(gzOut)) {
            gzos.write(payload);
        }
        byte[] gzRestored;
        try (GZIPInputStream gzis = new GZIPInputStream(new ByteArrayInputStream(gzOut.toByteArray()))) {
            gzRestored = Checks.readAllBytes(gzis);
        }
        Checks.assertEquals(new String(gzRestored, StandardCharsets.UTF_8), new String(payload, StandardCharsets.UTF_8), "GZIP round-trip");

        // Raw Deflater / Inflater
        Deflater def = new Deflater(Deflater.BEST_COMPRESSION);
        def.setInput(payload);
        def.finish();
        byte[] comp = new byte[256];
        int compLen = def.deflate(comp);
        def.end();

        Inflater inf = new Inflater();
        inf.setInput(comp, 0, compLen);
        byte[] uncomp = new byte[payload.length];
        int uncompLen = inf.inflate(uncomp);
        inf.end();
        Checks.assertEquals(uncompLen, payload.length, "Inflater length");
        Checks.assertEquals(new String(uncomp, StandardCharsets.UTF_8), new String(payload, StandardCharsets.UTF_8), "Deflater/Inflater round-trip");

        // JarOutputStream / JarInputStream with Manifest
        Manifest mf = new Manifest();
        mf.getMainAttributes().put(Attributes.Name.MANIFEST_VERSION, "1.0");
        mf.getMainAttributes().put(Attributes.Name.MAIN_CLASS, "Test");
        ByteArrayOutputStream jarOut = new ByteArrayOutputStream();
        try (JarOutputStream jos = new JarOutputStream(jarOut, mf)) {
            jos.putNextEntry(new JarEntry("data/hello.txt"));
            jos.write("jar-entry".getBytes(StandardCharsets.UTF_8));
            jos.closeEntry();
        }
        try (JarInputStream jis = new JarInputStream(new ByteArrayInputStream(jarOut.toByteArray()))) {
            Checks.assertEquals(jis.getManifest().getMainAttributes().getValue(Attributes.Name.MAIN_CLASS), "Test", "Manifest Main-Class");
            JarEntry entry = jis.getNextJarEntry();
            Checks.assertEquals(entry.getName(), "data/hello.txt", "JarEntry name");
            Checks.assertEquals(new String(Checks.readAllBytes(jis), StandardCharsets.UTF_8), "jar-entry", "JarEntry content");
        }

        // Adler32 & CRC32
        Adler32 a32 = new Adler32();
        a32.update("Wikipedia".getBytes(StandardCharsets.US_ASCII));
        Checks.assertEquals(a32.getValue(), 0x11E60398L, "Adler32 known vector");
        CRC32 crc = new CRC32();
        crc.update("123456789".getBytes(StandardCharsets.US_ASCII));
        Checks.assertEquals(crc.getValue(), 0xCBF43926L, "CRC32 known vector");

        randomAccessZip(payload);
        legacyEncodedZip();
        System.out.println("API.IONIO.ZIP_JAR_GZIP passed");
    }

    private static void legacyEncodedZip() throws Exception {
        Path path = Files.createTempFile("zip-latin1", ".zip");
        String[] names = {"café", "cafè", "ascii"};
        try {
            try (ZipOutputStream out = new ZipOutputStream(Files.newOutputStream(path), StandardCharsets.ISO_8859_1)) {
                out.setComment("résumé");
                for (int i = 0; i < names.length; i++) {
                    ZipEntry entry = new ZipEntry(names[i]);
                    entry.setComment("pièce " + i);
                    out.putNextEntry(entry);
                    out.write(i + 1);
                    out.closeEntry();
                }
            }
            try (ZipFile zip = new ZipFile(path.toFile(), StandardCharsets.ISO_8859_1)) {
                Checks.assertEquals("résumé", zip.getComment(), "archive comment in the requested charset");
                for (int i = 0; i < names.length; i++) {
                    ZipEntry entry = zip.getEntry(names[i]);
                    Checks.assertEquals(names[i], entry.getName(), "exact legacy-encoded name");
                    try (InputStream input = zip.getInputStream(entry)) {
                        Checks.assertEquals(i + 1, input.read(), "payload for each distinct name");
                        Checks.assertEquals(-1, input.read(), "end of entry");
                    }
                    Checks.assertEquals("pièce " + i, entry.getComment(), "entry comment in the requested charset");
                }
            }
        } finally {
            Files.deleteIfExists(path);
        }
    }

    private static void randomAccessZip(byte[] payload) throws Exception {
        Path file = Files.createTempFile("zip-access", ".zip");
        try {
            CRC32 checksum = new CRC32();
            checksum.update(payload);
            byte[] extra = {0x34, 0x12, 2, 0, 4, 5};
            try (ZipOutputStream out = new ZipOutputStream(Files.newOutputStream(file))) {
                out.setComment("archive comment");
                out.putNextEntry(new ZipEntry("assets/"));
                out.closeEntry();
                for (int method : new int[] {ZipEntry.STORED, ZipEntry.DEFLATED}) {
                    ZipEntry entry = new ZipEntry("assets/café-" + method);
                    entry.setMethod(method);
                    entry.setSize(payload.length);
                    entry.setCrc(checksum.getValue());
                    entry.setComment("entry comment");
                    entry.setExtra(extra);
                    out.putNextEntry(entry);
                    out.write(payload);
                    out.closeEntry();
                }
            }
            try (ZipFile zip = new ZipFile(file.toFile())) {
                Checks.assertEquals(3, zip.size(), "central directory size");
                Checks.assertEquals("archive comment", zip.getComment(), "archive comment");
                Checks.assertTrue(zip.getEntry("assets").isDirectory(), "directory lookup without slash");
                Checks.assertTrue(zip.getEntry("absent") == null, "absent entry");
                for (int method : new int[] {ZipEntry.STORED, ZipEntry.DEFLATED}) {
                    ZipEntry e = zip.getEntry("assets/café-" + method);
                    Checks.assertEquals(method, e.getMethod(), "compression method");
                    Checks.assertEquals((long) payload.length, e.getSize(), "uncompressed size");
                    Checks.assertEquals(checksum.getValue(), e.getCrc(), "entry CRC");
                    Checks.assertEquals("entry comment", e.getComment(), "entry comment");
                    Checks.assertTrue(Arrays.equals(extra, e.getExtra()), "extra field");
                    try (InputStream input = zip.getInputStream(e)) {
                        Checks.assertEquals(2L, input.skip(2), "skip prefix");
                        byte[] slice = new byte[9];
                        Checks.assertEquals(4, input.read(slice, 3, 4), "partial read");
                        Checks.assertTrue(Arrays.equals(Arrays.copyOfRange(payload, 2, 6),
                                Arrays.copyOfRange(slice, 3, 7)), "partial contents");
                        Checks.assertTrue(Arrays.equals(Arrays.copyOfRange(payload, 6, payload.length),
                                Checks.readAllBytes(input)), "remaining contents");
                        Checks.assertEquals(-1, input.read(), "end of entry");
                    }
                }
            }
        } finally {
            Files.deleteIfExists(file);
        }
    }
}
