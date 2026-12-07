import support.ClassBuilder;

public class Test {
    static final class BrokenLoader extends ClassLoader {
        private final boolean throwError;
        private final byte[] callerBytes;

        BrokenLoader(ClassLoader parent, byte[] callerBytes, boolean throwError) {
            super(parent);
            this.callerBytes = callerBytes;
            this.throwError = throwError;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (name.equals("MissingDep")) {
                if (throwError) {
                    throw new RuntimeException("loader-boom");
                }
                return null;
            }
            if (name.equals("Caller")) {
                Class<?> c = findLoadedClass(name);
                if (c == null) {
                    c = defineClass(name, callerBytes, 0, callerBytes.length);
                }
                if (resolve) resolveClass(c);
                return c;
            }
            return super.loadClass(name, resolve);
        }
    }

    private static byte[] buildCallerClass() {
        ClassBuilder cb = ClassBuilder.of("Caller").version(52, 0).withDefaultConstructor();
        int missingClass = cb.cp().classInfo("MissingDep");
        int ctorRef = cb.cp().methodRef("MissingDep", "<init>", "()V");
        byte[] code = new byte[] {
            (byte) 0xBB, (byte) (missingClass >> 8), (byte) missingClass,
            (byte) 0x59,
            (byte) 0xB7, (byte) (ctorRef >> 8), (byte) ctorRef,
            (byte) 0xB0
        };
        cb.withMethodRawCode(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "make", "()Ljava/lang/Object;", 2, 0, code);
        return cb.build();
    }

    public static void main(String[] args) throws Exception {
        byte[] callerBytes = buildCallerClass();

        BrokenLoader nullLoader = new BrokenLoader(Test.class.getClassLoader(), callerBytes, false);
        Class<?> c1 = Class.forName("Caller", true, nullLoader);
        try {
            c1.getMethod("make").invoke(null);
            System.out.println("NULL_DEP:UNEXPECTED_OK");
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            boolean ok = (cause instanceof NoClassDefFoundError) || (cause instanceof ClassNotFoundException);
            System.out.println("NULL_DEP:" + (ok ? "LINKAGE_ERR" : cause.getClass().getName()));
        }

        BrokenLoader errLoader = new BrokenLoader(Test.class.getClassLoader(), callerBytes, true);
        Class<?> c2 = Class.forName("Caller", true, errLoader);
        try {
            c2.getMethod("make").invoke(null);
            System.out.println("ERR_DEP:UNEXPECTED_OK");
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            boolean ok = (cause instanceof RuntimeException) || (cause instanceof LinkageError);
            System.out.println("ERR_DEP:" + (ok ? "EXPECTED_ERR" : cause.getClass().getName()));
        }
    }
}
