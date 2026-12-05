import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.util.Arrays;

public class Test {
    public static class SignedTarget {
        public static int value() {
            return 42;
        }
    }

    static final class SigningLoader extends ClassLoader {
        SigningLoader(ClassLoader parent) {
            super(parent);
        }

        Class<?> defineWithSigners(String name, byte[] bytes, Object[] signers) {
            Class<?> cls = defineClass(name, bytes, 0, bytes.length);
            setSigners(cls, signers);
            return cls;
        }

        void updateSigners(Class<?> cls, Object[] signers) {
            setSigners(cls, signers);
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
        System.out.println("default.object=" + (Test.class.getSigners() == null));
        System.out.println("default.primitive=" + (int.class.getSigners() == null));
        System.out.println("default.array=" + (String[].class.getSigners() == null));

        byte[] bytes = readClassBytes(SignedTarget.class);
        SigningLoader loader = new SigningLoader(Test.class.getClassLoader());
        Object[] expected = new Object[] { "cert-alpha", "cert-beta" };
        Class<?> defined = loader.defineWithSigners(SignedTarget.class.getName(), bytes, expected);

        Object[] actual = defined.getSigners();
        System.out.println("signers.nonNull=" + (actual != null));
        System.out.println("signers.equal=" + Arrays.equals(expected, actual));

        loader.updateSigners(defined, null);
        System.out.println("signers.cleared=" + (defined.getSigners() == null));
    }
}
