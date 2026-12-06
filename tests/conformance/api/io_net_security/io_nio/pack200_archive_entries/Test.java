import java.io.*;
import java.util.*;
import java.util.jar.*;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        Map<String, byte[]> expected = new TreeMap<>();
        expected.put("assets/", new byte[0]);
        expected.put("assets/empty", new byte[0]);
        expected.put("assets/nested/data.bin", new byte[]{0, 1, -1, 127, -128, 42});
        byte[] large = new byte[32768];
        for (int i = 0; i < large.length; i++) large[i] = (byte)(i * 13);
        expected.put("long.txt", large);
        ByteArrayOutputStream jarBytes = new ByteArrayOutputStream();
        try (JarOutputStream jar = new JarOutputStream(jarBytes)) {
            for (Map.Entry<String, byte[]> e : expected.entrySet()) {
                jar.putNextEntry(new JarEntry(e.getKey()));
                jar.write(e.getValue());
                jar.closeEntry();
            }
        }
        byte[] single = pack(jarBytes, "-1");
        unpack(single, expected, Pack200.Unpacker.FALSE);
        unpack(single, expected, Pack200.Unpacker.TRUE);
        unpack(pack(jarBytes, "1"), expected, Pack200.Unpacker.KEEP);
        System.out.println("Pack200 round-trip passed");
    }

    private static byte[] pack(ByteArrayOutputStream jarBytes, String segmentLimit) throws Exception {
        ByteArrayOutputStream packed = new ByteArrayOutputStream();
        try (JarInputStream input = new JarInputStream(new ByteArrayInputStream(jarBytes.toByteArray()))) {
            Pack200.Packer packer = Pack200.newPacker();
            packer.properties().put(Pack200.Packer.SEGMENT_LIMIT, segmentLimit);
            packer.pack(input, packed);
        }
        byte[] archive = packed.toByteArray();
        Checks.assertEquals(0xca, archive[0] & 255, "packed stream magic");
        return archive;
    }

    private static void unpack(byte[] archive, Map<String, byte[]> expected, String deflateHint) throws Exception {
        ByteArrayOutputStream restored = new ByteArrayOutputStream();
        try (JarOutputStream output = new JarOutputStream(restored)) {
            Pack200.Unpacker unpacker = Pack200.newUnpacker();
            unpacker.properties().put(Pack200.Unpacker.DEFLATE_HINT, deflateHint);
            unpacker.unpack(new ByteArrayInputStream(archive), output);
        }
        Set<String> seen = new TreeSet<>();
        try (JarInputStream input = new JarInputStream(new ByteArrayInputStream(restored.toByteArray()))) {
            for (JarEntry e; (e = input.getNextJarEntry()) != null; ) {
                ByteArrayOutputStream entry = new ByteArrayOutputStream();
                byte[] buf = new byte[509];
                for (int n; (n = input.read(buf)) != -1; ) entry.write(buf, 0, n);
                Checks.assertTrue(seen.add(e.getName()), "unique unpacked name");
                Checks.assertTrue(Arrays.equals(expected.get(e.getName()), entry.toByteArray()), e.getName());
                if (entry.size() > 0 && !Pack200.Unpacker.KEEP.equals(deflateHint)) {
                    Checks.assertEquals(Pack200.Unpacker.TRUE.equals(deflateHint) ? JarEntry.DEFLATED : JarEntry.STORED, e.getMethod(), "deflate hint");
                }
            }
        }
        Checks.assertEquals(expected.keySet(), seen, "unpacked entries across segments");
    }
}
