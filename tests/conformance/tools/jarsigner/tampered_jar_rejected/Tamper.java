import java.io.ByteArrayOutputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.util.Enumeration;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.jar.JarOutputStream;

public class Tamper {
    public static void main(String[] args) throws Exception {
        String inPath = args[0];
        String outPath = args[1];
        try (JarFile jf = new JarFile(inPath, false);
             JarOutputStream jos = new JarOutputStream(new FileOutputStream(outPath))) {
            Enumeration<JarEntry> entries = jf.entries();
            while (entries.hasMoreElements()) {
                JarEntry e = entries.nextElement();
                JarEntry copy = new JarEntry(e.getName());
                jos.putNextEntry(copy);
                if (!e.isDirectory()) {
                    ByteArrayOutputStream baos = new ByteArrayOutputStream();
                    try (InputStream is = jf.getInputStream(e)) {
                        byte[] buf = new byte[4096];
                        int n;
                        while ((n = is.read(buf)) >= 0) {
                            baos.write(buf, 0, n);
                        }
                    }
                    byte[] data = baos.toByteArray();
                    if ("App.class".equals(e.getName()) && data.length > 0) {
                        data[data.length - 1] ^= 0x01;
                    }
                    jos.write(data);
                }
                jos.closeEntry();
            }
        }
    }
}
