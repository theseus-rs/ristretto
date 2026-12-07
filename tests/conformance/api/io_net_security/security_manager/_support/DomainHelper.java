import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URL;
import java.security.CodeSource;
import java.security.Permission;
import java.security.Permissions;
import java.security.ProtectionDomain;
import java.security.cert.Certificate;

public final class DomainHelper {
    private DomainHelper() {}

    public interface Action {
        Object run() throws Exception;
    }

    public static byte[] readClassBytes(Class<?> cls) throws IOException {
        String resource = cls.getName().replace('.', '/') + ".class";
        ClassLoader cl = cls.getClassLoader();
        InputStream in = cl != null ? cl.getResourceAsStream(resource)
                                    : ClassLoader.getSystemResourceAsStream(resource);
        if (in == null) {
            throw new IOException("missing class resource: " + resource);
        }
        try {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) != -1) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        } finally {
            in.close();
        }
    }

    /**
     * Defines {@code templateClass} (and any extra sibling/nested classes) in a fresh child
     * ClassLoader with a static {@link ProtectionDomain} granting only {@code granted}.
     */
    public static Class<?> loadInStaticDomain(
            Class<?> templateClass,
            String codeBaseUrl,
            Permission... granted) throws Exception {
        return loadGroupInStaticDomain(new Class<?>[]{templateClass}, codeBaseUrl, granted)[0];
    }

    public static Class<?>[] loadGroupInStaticDomain(
            Class<?>[] classes,
            String codeBaseUrl,
            Permission... granted) throws Exception {
        Permissions perms = new Permissions();
        if (granted != null) {
            for (Permission p : granted) {
                if (p != null) {
                    perms.add(p);
                }
            }
        }
        URL url = codeBaseUrl != null ? new URL(codeBaseUrl) : null;
        CodeSource cs = new CodeSource(url, (Certificate[]) null);
        final ProtectionDomain pd = new ProtectionDomain(cs, perms);
        final byte[][] allBytes = new byte[classes.length][];
        final String[] names = new String[classes.length];
        for (int i = 0; i < classes.length; i++) {
            names[i] = classes[i].getName();
            allBytes[i] = readClassBytes(classes[i]);
        }
        ClassLoader parent = classes[0].getClassLoader();
        ClassLoader loader = new ClassLoader(parent) {
            @Override
            protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                for (int i = 0; i < names.length; i++) {
                    if (names[i].equals(name)) {
                        Class<?> c = findLoadedClass(name);
                        if (c == null) {
                            c = defineClass(name, allBytes[i], 0, allBytes[i].length, pd);
                        }
                        if (resolve) {
                            resolveClass(c);
                        }
                        return c;
                    }
                }
                return super.loadClass(name, resolve);
            }
        };
        Class<?>[] loaded = new Class<?>[classes.length];
        for (int i = 0; i < classes.length; i++) {
            loaded[i] = loader.loadClass(names[i]);
        }
        return loaded;
    }

    /**
     * Defines {@code templateClass} in a fresh child ClassLoader with a dynamic 4-arg
     * {@link ProtectionDomain} backed by the active {@link java.security.Policy}.
     */
    public static Class<?> loadInDynamicDomain(Class<?> templateClass, URL codeBase) throws Exception {
        final String targetName = templateClass.getName();
        final byte[] bytes = readClassBytes(templateClass);
        final CodeSource cs = new CodeSource(codeBase, (Certificate[]) null);
        ClassLoader loader = new ClassLoader(templateClass.getClassLoader()) {
            private final ProtectionDomain pd = new ProtectionDomain(cs, null, this, null);

            @Override
            protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
                if (targetName.equals(name)) {
                    Class<?> c = findLoadedClass(name);
                    if (c == null) {
                        c = defineClass(name, bytes, 0, bytes.length, pd);
                    }
                    if (resolve) {
                        resolveClass(c);
                    }
                    return c;
                }
                return super.loadClass(name, resolve);
            }
        };
        return loader.loadClass(targetName);
    }

    public static String invokeOutcome(Action action) {
        try {
            Object v = action.run();
            return "OK:" + v;
        } catch (Throwable t) {
            return "THREW:" + t.getClass().getName();
        }
    }
}
