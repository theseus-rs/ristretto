import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.lang.instrument.Instrumentation;
import java.lang.reflect.Method;
import java.util.jar.Attributes;
import java.util.jar.JarEntry;
import java.util.jar.JarOutputStream;
import java.util.jar.Manifest;

public class Test {
    static byte[] readClassBytes(Class<?> cls) throws Exception {
        String res = cls.getName().replace('.', '/') + ".class";
        try (InputStream in = cls.getClassLoader().getResourceAsStream(res)) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    public static void main(String[] args) throws Exception {
        Manifest manifest = new Manifest();
        Attributes attrs = manifest.getMainAttributes();
        attrs.put(Attributes.Name.MANIFEST_VERSION, "1.0");
        attrs.putValue("Launcher-Agent-Class", "DynamicAgent");
        attrs.putValue("Can-Retransform-Classes", "true");

        File jarFile = File.createTempFile("ristretto_dynamic_agent_", ".jar");
        jarFile.deleteOnExit();
        try (JarOutputStream jos = new JarOutputStream(new FileOutputStream(jarFile), manifest)) {
            jos.putNextEntry(new JarEntry("DynamicAgent.class"));
            jos.write(readClassBytes(DynamicAgent.class));
            jos.closeEntry();
        }

        Class<?> implClass = Class.forName("sun.instrument.InstrumentationImpl");
        Method loadAgent = implClass.getMethod("loadAgent", String.class);
        loadAgent.invoke(null, jarFile.getAbsolutePath());

        System.out.println("agentmainRan=" + DynamicAgent.ran);
        System.out.println("canRetransform=" + DynamicAgent.canRetransform);
        System.out.println("sizePositive=" + (DynamicAgent.sampleSize > 0));
    }
}

class DynamicAgent {
    static volatile boolean ran;
    static volatile boolean canRetransform;
    static volatile long sampleSize;

    public static void agentmain(String args, Instrumentation inst) {
        ran = true;
        canRetransform = inst.isRetransformClassesSupported();
        sampleSize = inst.getObjectSize(new Object());
    }
}
