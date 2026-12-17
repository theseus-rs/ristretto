import java.io.*;
import java.nio.file.*;
import java.util.*;
import static java.nio.charset.StandardCharsets.UTF_8;

/**
 * One VM per corpus. Each accepted case has its own defining loader, even if
 * the same binary name occurs thousands of times. No application classes,
 * service providers or processors are inherited by the generated programs.
 */
final class Verify {
    static final class Loader extends ClassLoader {
        private final Map<String, byte[]> files;
        Loader(Map<String, byte[]> files) {
            super(ClassLoader.getPlatformClassLoader());
            this.files = files;
        }
        @Override protected Class<?> findClass(String name) throws ClassNotFoundException {
            byte[] bytes = files.get(name);
            if (bytes == null) throw new ClassNotFoundException(name);
            return defineClass(name, bytes, 0, bytes.length);
        }
        void check(String value) throws ReflectiveOperationException {
            for (String name : files.keySet()) {
                Class<?> type = Class.forName(name, false, this);
                type.getDeclaredConstructors();
                type.getDeclaredMethods();
                type.getDeclaredFields();
            }
            if (!value.isEmpty()) {
                var observe = loadClass("Probe").getDeclaredMethod("observe");
                observe.setAccessible(true);
                Object actual = observe.invoke(null);
                if (!value.equals(actual)) throw new AssertionError("expected " + value + ", got " + actual);
            }
        }
    }
    static byte[] bytes(DataInputStream in) throws IOException {
        byte[] b = new byte[in.readInt()];
        in.readFully(b);
        return b;
    }
    static String text(DataInputStream in) throws IOException {
        return new String(bytes(in), UTF_8);
    }

    public static void main(String[] args) throws Exception {
        Path batch = Path.of(args[0]);
        int verified = 0, executed = 0, failures = 0;
        try (var in = new DataInputStream(new BufferedInputStream(Files.newInputStream(batch)))) {
            int count = in.readInt();
            for (int i = 0; i < count; i++) {
                String id = text(in), source = text(in), value = text(in);
                var classes = new HashMap<String, byte[]>();
                for (int n = in.readInt(); n > 0; n--) classes.put(text(in), bytes(in));
                if (classes.isEmpty()) throw new IOException("missing classes for " + id);
                try {
                    new Loader(classes).check(value);
                    verified += classes.size();
                    if (!value.isEmpty()) executed++;
                } catch (ReflectiveOperationException | LinkageError | AssertionError e) {
                    System.err.println(id + "\n" + source);
                    e.printStackTrace();
                    failures++;
                }
            }
            if (in.read() != -1) throw new IOException("trailing data");
        }
        System.out.printf("JVM verified %d classes and executed %d observations%n", verified, executed);
        if (failures != 0) throw new AssertionError(failures + " JVM failures");
    }
}
