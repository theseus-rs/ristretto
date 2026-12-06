import support.ClassBuilder;

public class Test {
    static final class ChildFirstLoader extends ClassLoader {
        private final String ownClass;
        private final byte[] ownBytes;
        private final String secondClass;
        private final byte[] secondBytes;

        ChildFirstLoader(ClassLoader parent, String ownClass, byte[] ownBytes, String secondClass, byte[] secondBytes) {
            super(parent);
            this.ownClass = ownClass;
            this.ownBytes = ownBytes;
            this.secondClass = secondClass;
            this.secondBytes = secondBytes;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if (name.equals(ownClass)) {
                Class<?> c = findLoadedClass(name);
                if (c == null) c = defineClass(name, ownBytes, 0, ownBytes.length);
                if (resolve) resolveClass(c);
                return c;
            }
            if (secondClass != null && name.equals(secondClass)) {
                Class<?> c = findLoadedClass(name);
                if (c == null) c = defineClass(name, secondBytes, 0, secondBytes.length);
                if (resolve) resolveClass(c);
                return c;
            }
            return super.loadClass(name, resolve);
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] tokenBytes = ClassBuilder.of("Token").version(52, 0).withDefaultConstructor().build();
        byte[] baseBytes = ClassBuilder.of("BaseHolder")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethodRawCode(ClassBuilder.ACC_PUBLIC, "getToken", "()LToken;", 1, 1, new byte[] {
                    (byte) 0x01, // aconst_null
                    (byte) 0xB0  // areturn
                })
                .build();
        byte[] subBytes = ClassBuilder.of("SubHolder")
                .version(52, 0)
                .superClass("BaseHolder")
                .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1, c -> c
                        .aload(0)
                        .invokespecial("BaseHolder", "<init>", "()V")
                        .returnVoid())
                .withMethodRawCode(ClassBuilder.ACC_PUBLIC, "getToken", "()LToken;", 1, 1, new byte[] {
                    (byte) 0x01,
                    (byte) 0xB0
                })
                .build();

        ChildFirstLoader parentLoader = new ChildFirstLoader(
                Test.class.getClassLoader(), "Token", tokenBytes, "BaseHolder", baseBytes);
        ChildFirstLoader childLoader = new ChildFirstLoader(
                parentLoader, "Token", tokenBytes, "SubHolder", subBytes);

        // Force both loaders to resolve their distinct Token classes, then override getToken()LToken;
        Class<?> parentToken = parentLoader.loadClass("Token");
        Class<?> childToken = childLoader.loadClass("Token");
        System.out.println("DISTINCT_TOKENS:" + (parentToken != childToken));

        try {
            Class<?> baseCls = parentLoader.loadClass("BaseHolder");
            Class<?> subCls = childLoader.loadClass("SubHolder");
            Object subInst = subCls.getDeclaredConstructor().newInstance();
            baseCls.getMethod("getToken").invoke(subInst);
            System.out.println("CONSTRAINT:UNEXPECTED_OK");
        } catch (LinkageError e) {
            System.out.println("CONSTRAINT:LinkageError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            System.out.println("CONSTRAINT:" + (cause instanceof LinkageError ? "LinkageError" : cause.getClass().getName()));
        }
    }
}
