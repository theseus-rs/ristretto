import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.InvocationTargetException;
import java.util.HashMap;
import java.util.Map;

public class Test {
    private static byte[] readClassBytes(String resourceName) throws IOException {
        try (InputStream in = Test.class.getResourceAsStream(resourceName)) {
            if (in == null) {
                throw new IOException("Missing resource: " + resourceName);
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buf = new byte[4096];
            int n;
            while ((n = in.read(buf)) >= 0) {
                out.write(buf, 0, n);
            }
            return out.toByteArray();
        }
    }

    private static class ChildFirstLoader extends ClassLoader {
        private final Map<String, byte[]> classes;

        ChildFirstLoader(Map<String, byte[]> classes) {
            super(Test.class.getClassLoader());
            this.classes = classes;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            synchronized (getClassLoadingLock(name)) {
                Class<?> c = findLoadedClass(name);
                if (c == null) {
                    byte[] bytes = classes.get(name);
                    if (bytes != null) {
                        c = defineClass(name, bytes, 0, bytes.length);
                    } else {
                        c = super.loadClass(name, false);
                    }
                }
                if (resolve) {
                    resolveClass(c);
                }
                return c;
            }
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] helperBytes = readClassBytes("IsolatedHelper.class");
        byte[] customExBytes = readClassBytes("IsolatedCustomEx.class");

        Map<String, byte[]> map1 = new HashMap<String, byte[]>();
        map1.put("IsolatedHelper", helperBytes);
        map1.put("IsolatedCustomEx", customExBytes);
        ChildFirstLoader loader1 = new ChildFirstLoader(map1);

        Map<String, byte[]> map2 = new HashMap<String, byte[]>();
        map2.put("IsolatedHelper", helperBytes);
        map2.put("IsolatedCustomEx", customExBytes);
        ChildFirstLoader loader2 = new ChildFirstLoader(map2);

        Class<?> h1 = loader1.loadClass("IsolatedHelper");
        Class<?> h2 = loader2.loadClass("IsolatedHelper");

        // Loader 1 loads the native library and calls native method.
        h1.getMethod("loadLib").invoke(null);
        System.out.println("L1_PING:" + h1.getMethod("ping").invoke(null));

        // FindClass inside native method resolves using caller's defining ClassLoader (loader1).
        Class<?> foundEx = (Class<?>) h1.getMethod("findCustomClass").invoke(null);
        System.out.println("L1_FIND_SAME_LOADER:" + (foundEx.getClassLoader() == loader1));

        // ThrowNew instantiates custom exception defined in loader1.
        try {
            h1.getMethod("throwCustomException").invoke(null);
            System.out.println("L1_THROW:UNEXPECTED_OK");
        } catch (InvocationTargetException ite) {
            Throwable cause = ite.getCause();
            System.out.println("L1_THROW:" + cause.getClass().getName()
                + ":" + (cause.getClass().getClassLoader() == loader1)
                + ":" + cause.getMessage());
        }

        // Loader 2 cannot load the same native library (ClassLoader exclusivity).
        try {
            h2.getMethod("loadLib").invoke(null);
            System.out.println("L2_LOAD:UNEXPECTED_OK");
        } catch (InvocationTargetException ite) {
            System.out.println("L2_LOAD:" + ite.getCause().getClass().getSimpleName());
        }

        // Loader 2 cannot resolve symbols loaded by Loader 1.
        try {
            h2.getMethod("ping").invoke(null);
            System.out.println("L2_PING:UNEXPECTED_OK");
        } catch (InvocationTargetException ite) {
            System.out.println("L2_PING:" + ite.getCause().getClass().getSimpleName());
        }

        // FindClass accepts HotSpot's `L...;` descriptor form and rejects dotted/primitive/empty names.
        Class<?> descStr = (Class<?>) h1.getMethod("findByName", String.class)
            .invoke(null, "Ljava/lang/String;");
        System.out.println("DESC_NAME:" + (descStr == String.class));

        String[] badNames = new String[] { "java.lang.String", "int", "L;", "", "Lint;", "Lvoid;", "L[I;" };
        for (int i = 0; i < badNames.length; i++) {
            try {
                h1.getMethod("findByName", String.class).invoke(null, badNames[i]);
                System.out.println("BAD_NAME_" + i + ":UNEXPECTED_OK");
            } catch (InvocationTargetException ite) {
                System.out.println("BAD_NAME_" + i + ":" + ite.getCause().getClass().getSimpleName());
            }
        }

        // DefineClass rejects duplicate class definition in the same loader with LinkageError.
        try {
            h1.getMethod("defineDuplicate", String.class, ClassLoader.class, byte[].class)
                .invoke(null, "IsolatedCustomEx", loader1, customExBytes);
            System.out.println("DUP_DEFINE:UNEXPECTED_OK");
        } catch (InvocationTargetException ite) {
            System.out.println("DUP_DEFINE:" + ite.getCause().getClass().getSimpleName());
        }
    }
}
