import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.util.jar.Attributes;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.jar.JarOutputStream;
import java.util.jar.Manifest;
import java.util.zip.ZipFile;

public class Test {
    private static String readEntry(JarFile jf, String name) throws Exception {
        JarEntry je = jf.getJarEntry(name);
        if (je == null) {
            return "null";
        }
        try (InputStream in = jf.getInputStream(je)) {
            return new String(in.readAllBytes(), StandardCharsets.UTF_8);
        }
    }

    public static void main(String[] args) throws Exception {
        File tmp = Files.createTempFile("conformance-mrjar-", ".jar").toFile();
        try {
            Manifest mf = new Manifest();
            mf.getMainAttributes().put(Attributes.Name.MANIFEST_VERSION, "1.0");
            mf.getMainAttributes().put(Attributes.Name.MULTI_RELEASE, "true");
            try (JarOutputStream jos = new JarOutputStream(new FileOutputStream(tmp), mf)) {
                jos.putNextEntry(new JarEntry("res/greeting.txt"));
                jos.write("base-v8".getBytes(StandardCharsets.UTF_8));
                jos.closeEntry();

                jos.putNextEntry(new JarEntry("META-INF/versions/11/res/greeting.txt"));
                jos.write("override-v11".getBytes(StandardCharsets.UTF_8));
                jos.closeEntry();
            }

            try (JarFile jfBase = new JarFile(tmp, true, ZipFile.OPEN_READ, JarFile.baseVersion())) {
                System.out.println("IS_MR:" + jfBase.isMultiRelease());
                System.out.println("BASE:" + readEntry(jfBase, "res/greeting.txt"));
            }
            try (JarFile jf11 = new JarFile(tmp, true, ZipFile.OPEN_READ, Runtime.Version.parse("11"))) {
                System.out.println("V11:" + readEntry(jf11, "res/greeting.txt"));
            }
        } finally {
            tmp.delete();
        }
    }
}
