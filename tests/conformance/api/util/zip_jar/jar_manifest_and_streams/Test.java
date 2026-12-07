import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.jar.Attributes;
import java.util.jar.JarEntry;
import java.util.jar.JarInputStream;
import java.util.jar.JarOutputStream;
import java.util.jar.Manifest;

public class Test {
    public static void main(String[] args) throws Exception {
        Manifest mf = new Manifest();
        Attributes main = mf.getMainAttributes();
        main.put(Attributes.Name.MANIFEST_VERSION, "1.0");
        main.put(Attributes.Name.MAIN_CLASS, "com.example.App");
        StringBuilder longVal = new StringBuilder();
        for (int i = 0; i < 12; i++) {
            longVal.append("segment-").append(i).append("-value;");
        }
        main.putValue("X-Long-Wrapped", longVal.toString());

        Attributes entryAttrs = new Attributes();
        entryAttrs.putValue("Custom-Tag", "entry-ok");
        mf.getEntries().put("data/info.txt", entryAttrs);

        ByteArrayOutputStream baos = new ByteArrayOutputStream();
        try (JarOutputStream jos = new JarOutputStream(baos, mf)) {
            jos.putNextEntry(new JarEntry("data/info.txt"));
            jos.write("jar-payload".getBytes(StandardCharsets.UTF_8));
            jos.closeEntry();
        }

        try (JarInputStream jis = new JarInputStream(new ByteArrayInputStream(baos.toByteArray()))) {
            Manifest readMf = jis.getManifest();
            Attributes rm = readMf.getMainAttributes();
            System.out.println("MAIN:" + rm.getValue("main-class")); // case-insensitive lookup
            System.out.println("LONG_EQ:" + longVal.toString().equals(rm.getValue("X-Long-Wrapped")));
            JarEntry je = jis.getNextJarEntry();
            System.out.println("ENTRY:" + je.getName() + "|ATTR:" + je.getAttributes().getValue("Custom-Tag"));
            byte[] buf = new byte[64];
            int n = jis.read(buf);
            System.out.println("CONTENT:" + new String(buf, 0, n, StandardCharsets.UTF_8));
        }
    }
}
