import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.URL;
import java.nio.ByteBuffer;
import java.security.CodeSource;
import java.security.Permissions;
import java.security.ProtectionDomain;
import java.security.cert.Certificate;

public class Test {
    public static class Payload {
        public static String tag() {
            return "payload-ok";
        }
    }

    static final class DomainClassLoader extends ClassLoader {
        private final ProtectionDomain domain;

        DomainClassLoader(ClassLoader parent, ProtectionDomain domain) {
            super(parent);
            this.domain = domain;
        }

        Class<?> definePayload(String binaryName, byte[] bytes) {
            return defineClass(binaryName, bytes, 0, bytes.length, domain);
        }

        Class<?> definePayload(String binaryName, ByteBuffer bytes) {
            return defineClass(binaryName, bytes, domain);
        }
    }

    private static byte[] readClassBytes(Class<?> cls) throws IOException {
        String resource = cls.getName().replace('.', '/') + ".class";
        try (InputStream in = cls.getClassLoader().getResourceAsStream(resource)) {
            if (in == null) {
                throw new IOException("missing resource: " + resource);
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) != -1) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    public static void main(String[] args) throws Exception {
        URL location = new URL("file:/synthetic/custom-code-source.jar");
        CodeSource codeSource = new CodeSource(location, (Certificate[]) null);
        ProtectionDomain expectedDomain = new ProtectionDomain(codeSource, new Permissions());

        byte[] bytes = readClassBytes(Payload.class);
        DomainClassLoader loader = new DomainClassLoader(Test.class.getClassLoader(), expectedDomain);
        checkPayload(loader.definePayload(Payload.class.getName(), bytes), loader, expectedDomain, location);

        if ("1.8".equals(System.getProperty("java.specification.version"))) {
            java.lang.reflect.Method legacy = ClassLoader.class.getDeclaredMethod("defineClass0",
                    String.class, byte[].class, int.class, int.class, ProtectionDomain.class);
            legacy.setAccessible(true);
            byte[] framed = new byte[bytes.length + 5];
            System.arraycopy(bytes, 0, framed, 3, bytes.length);
            for (String name : new String[]{Payload.class.getName(), null}) {
                DomainClassLoader legacyLoader = new DomainClassLoader(Test.class.getClassLoader(), expectedDomain);
                Class<?> defined = (Class<?>) legacy.invoke(legacyLoader, name, framed, 3, bytes.length, expectedDomain);
                checkPayload(defined, legacyLoader, expectedDomain, location);
            }
        }

        ByteBuffer storage = ByteBuffer.allocateDirect(bytes.length + 16);
        storage.position(3);
        ByteBuffer window = storage.slice();
        window.position(4);
        window.put(bytes);
        window.flip();
        window.position(4);
        ByteBuffer input = window.asReadOnlyBuffer();
        DomainClassLoader directLoader = new DomainClassLoader(Test.class.getClassLoader(), expectedDomain);
        Class<?> fromBuffer = directLoader.definePayload(Payload.class.getName(), input);
        checkPayload(fromBuffer, directLoader, expectedDomain, location);
        if (input.position() != 4 || input.remaining() != bytes.length) {
            throw new AssertionError("direct buffer range changed after class definition");
        }
        System.out.println("API.LANG.CLASSLOADER_PROTECTION_DOMAIN passed");
    }

    private static void checkPayload(Class<?> defined, ClassLoader loader,
                                     ProtectionDomain expectedDomain, URL location) throws Exception {
        if (defined.getClassLoader() != loader) {
            throw new AssertionError("wrong defining loader");
        }
        ProtectionDomain actualDomain = defined.getProtectionDomain();
        if (actualDomain != expectedDomain) {
            throw new AssertionError("expected exact ProtectionDomain instance, got: " + actualDomain);
        }
        CodeSource actualSource = actualDomain.getCodeSource();
        if (actualSource == null || !location.equals(actualSource.getLocation())) {
            throw new AssertionError("unexpected CodeSource: " + actualSource);
        }
        Object tag = defined.getMethod("tag").invoke(null);
        if (!"payload-ok".equals(tag)) {
            throw new AssertionError("unexpected tag: " + tag);
        }
    }
}
