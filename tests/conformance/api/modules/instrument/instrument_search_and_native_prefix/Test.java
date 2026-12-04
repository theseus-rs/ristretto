import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.lang.instrument.ClassFileTransformer;
import java.lang.instrument.Instrumentation;
import java.nio.charset.StandardCharsets;
import java.security.ProtectionDomain;
import java.util.jar.JarEntry;
import java.util.jar.JarFile;
import java.util.jar.JarOutputStream;

public class Test {
    static File createResourceJar(String entryName, String content) throws Exception {
        File tmp = File.createTempFile("ristretto_inst_search_", ".jar");
        tmp.deleteOnExit();
        try (JarOutputStream jos = new JarOutputStream(new FileOutputStream(tmp))) {
            jos.putNextEntry(new JarEntry(entryName));
            jos.write(content.getBytes(StandardCharsets.UTF_8));
            jos.closeEntry();
        }
        return tmp;
    }

    public static void main(String[] args) throws Exception {
        Instrumentation inst = SearchAgent.instrumentation;

        // 1. appendToSystemClassLoaderSearch
        String resName = "ristretto/dynamic/sys_probe.txt";
        File sysJarFile = createResourceJar(resName, "SYS_JAR_OK");
        try (JarFile jf = new JarFile(sysJarFile)) {
            inst.appendToSystemClassLoaderSearch(jf);
        }
        String sysContent;
        try (InputStream in = ClassLoader.getSystemClassLoader().getResourceAsStream(resName)) {
            if (in == null) {
                sysContent = "NULL";
            } else {
                byte[] buf = new byte[64];
                int n = in.read(buf);
                sysContent = new String(buf, 0, n, StandardCharsets.UTF_8);
            }
        }
        System.out.println("sysJarResource=" + sysContent);

        // 2. appendToBootstrapClassLoaderSearch
        File bootJarFile = createResourceJar("ristretto/dynamic/boot_probe.txt", "BOOT_JAR_OK");
        try (JarFile jf = new JarFile(bootJarFile)) {
            inst.appendToBootstrapClassLoaderSearch(jf);
        }
        System.out.println("bootJarAppended=true");

        // 3. setNativeMethodPrefix
        ClassFileTransformer t1 = new ClassFileTransformer() {
            @Override
            public byte[] transform(
                ClassLoader loader,
                String className,
                Class<?> classBeingRedefined,
                ProtectionDomain protectionDomain,
                byte[] classfileBuffer
            ) {
                return null;
            }
        };
        ClassFileTransformer unregistered = new ClassFileTransformer() {
            @Override
            public byte[] transform(
                ClassLoader loader,
                String className,
                Class<?> classBeingRedefined,
                ProtectionDomain protectionDomain,
                byte[] classfileBuffer
            ) {
                return null;
            }
        };
        boolean iaeUnregistered = false;
        try {
            inst.setNativeMethodPrefix(unregistered, "wrap_");
        } catch (IllegalArgumentException e) {
            iaeUnregistered = true;
        }
        System.out.println("iaeUnregistered=" + iaeUnregistered);

        inst.addTransformer(t1, false);
        inst.setNativeMethodPrefix(t1, "wrap_");
        inst.setNativeMethodPrefix(t1, null);
        inst.removeTransformer(t1);
        System.out.println("nativePrefixCycle=true");
    }
}

class SearchAgent {
    static volatile Instrumentation instrumentation;

    public static void premain(String args, Instrumentation inst) {
        instrumentation = inst;
    }
}
