import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.lang.instrument.Instrumentation;
import java.lang.reflect.Method;
import java.nio.file.Files;
import java.util.jar.Attributes;
import java.util.jar.JarEntry;
import java.util.jar.JarOutputStream;
import java.util.jar.Manifest;

public class Test {
    static byte[] readClassBytes(String name) throws Exception {
        try (InputStream in = Test.class.getResourceAsStream("/" + name + ".class")) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    static File writeJar(File directory, String name, Manifest manifest, String entry, byte[] contents)
            throws Exception {
        File jar = new File(directory, name);
        jar.deleteOnExit();
        try (JarOutputStream out = new JarOutputStream(new FileOutputStream(jar), manifest)) {
            out.putNextEntry(new JarEntry(entry));
            out.write(contents);
            out.closeEntry();
        }
        return jar;
    }

    public static void main(String[] args) throws Exception {
        Manifest manifest = new Manifest();
        Attributes attrs = manifest.getMainAttributes();
        attrs.put(Attributes.Name.MANIFEST_VERSION, "1.0");
        attrs.putValue("Launcher-Agent-Class", "DynamicAgent");
        attrs.putValue("Can-Retransform-Classes", "true");
        attrs.putValue("Boot-Class-Path", "boot.jar");

        File directory = Files.createTempDirectory("dynamic agent ").toFile();
        directory.deleteOnExit();
        Manifest library = new Manifest();
        library.getMainAttributes().put(Attributes.Name.MANIFEST_VERSION, "1.0");
        writeJar(directory, "boot.jar", library, "BootProbe.class", readClassBytes("BootProbe"));
        File jarFile = writeJar(directory, "agent.jar", manifest, "DynamicAgent.class", readClassBytes("DynamicAgent"));

        Class<?> implClass = Class.forName("sun.instrument.InstrumentationImpl");
        Method loadAgent = implClass.getMethod("loadAgent", String.class);
        loadAgent.invoke(null, jarFile.getAbsolutePath());

        System.out.println("agentmainRan=" + DynamicAgent.ran);
        System.out.println("canRetransform=" + DynamicAgent.canRetransform);
        System.out.println("sizePositive=" + (DynamicAgent.sampleSize > 0));
        System.out.println("bootstrapCompanion=" + DynamicAgent.bootstrapCompanion);
    }
}

class DynamicAgent {
    static volatile boolean ran;
    static volatile boolean canRetransform;
    static volatile long sampleSize;
    static volatile boolean bootstrapCompanion;

    public static void agentmain(String args, Instrumentation inst) throws Exception {
        ran = true;
        canRetransform = inst.isRetransformClassesSupported();
        sampleSize = inst.getObjectSize(new Object());
        bootstrapCompanion = Class.forName("BootProbe", false, null).getClassLoader() == null;
    }
}

class BootProbe {}
