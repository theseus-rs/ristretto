import java.io.*;
import java.nio.charset.StandardCharsets;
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

        System.out.println("API.IONIO.ZIP_JAR_GZIP passed");
    }
}
