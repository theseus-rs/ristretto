import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.ObjectInputStream;
import java.io.ObjectOutputStream;
import java.io.Serializable;
import java.util.HashMap;
import java.util.Map;

public class Test {
    public static class CustomPayload implements Serializable {
        private static final long serialVersionUID = 1L;
        public final String label;
        public final int count;

        public CustomPayload(String label, int count) {
            this.label = label;
            this.count = count;
        }
    }

    public static class Runner {
        public static String roundTrip() throws Exception {
            CustomPayload original = new CustomPayload("isolated", 42);
            ByteArrayOutputStream outBytes = new ByteArrayOutputStream();
            try (ObjectOutputStream oos = new ObjectOutputStream(outBytes)) {
                oos.writeObject(original);
            }
            Object decoded;
            try (ObjectInputStream ois = new ObjectInputStream(new ByteArrayInputStream(outBytes.toByteArray()))) {
                decoded = ois.readObject();
            }
            if (decoded.getClass() != CustomPayload.class) {
                throw new AssertionError("wrong class: " + decoded.getClass()
                        + " loader=" + decoded.getClass().getClassLoader());
            }
            if (decoded.getClass().getClassLoader() != Runner.class.getClassLoader()) {
                throw new AssertionError("wrong classloader: " + decoded.getClass().getClassLoader());
            }
            CustomPayload payload = (CustomPayload) decoded;
            return payload.label + ":" + payload.count;
        }
    }

    static final class IsolatedLoader extends ClassLoader {
        private final Map<String, byte[]> definitions;

        IsolatedLoader(Map<String, byte[]> definitions) {
            super(null); // bootstrap parent only; system classpath cannot resolve isolated classes
            this.definitions = definitions;
        }

        @Override
        protected Class<?> findClass(String name) throws ClassNotFoundException {
            byte[] bytes = definitions.get(name);
            if (bytes == null) {
                throw new ClassNotFoundException(name);
            }
            return defineClass(name, bytes, 0, bytes.length);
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
        Map<String, byte[]> defs = new HashMap<String, byte[]>();
        defs.put(CustomPayload.class.getName(), readClassBytes(CustomPayload.class));
        defs.put(Runner.class.getName(), readClassBytes(Runner.class));

        IsolatedLoader loader = new IsolatedLoader(defs);
        Class<?> runnerClass = loader.loadClass(Runner.class.getName());
        if (runnerClass.getClassLoader() != loader) {
            throw new AssertionError("runner not loaded by IsolatedLoader");
        }
        Object result = runnerClass.getMethod("roundTrip").invoke(null);
        if (!"isolated:42".equals(result)) {
            throw new AssertionError("unexpected roundTrip result: " + result);
        }
        System.out.println("API.STDLIB.SERIALIZATION_CUSTOM_CLASSLOADER passed");
    }
}
