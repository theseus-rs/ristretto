import support.ClassBuilder;
import support.CodeBuilder;

public class Test {
    static final class NullReturningLoader extends ClassLoader {
        private final byte[] helperBytes;

        NullReturningLoader(ClassLoader parent, byte[] helperBytes) {
            super(parent);
            this.helperBytes = helperBytes;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            if ("NullTarget".equals(name)) {
                return null;
            }
            if ("ThrowingTarget".equals(name)) {
                throw new RuntimeException("loader-boom");
            }
            if ("CallerHelper".equals(name)) {
                Class<?> c = findLoadedClass(name);
                if (c == null) {
                    c = defineClass(name, helperBytes, 0, helperBytes.length);
                }
                if (resolve) {
                    resolveClass(c);
                }
                return c;
            }
            return super.loadClass(name, resolve);
        }
    }

    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("CallerHelper")
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "loadNull",
                        "()Ljava/lang/Object;", 2, 0, new ClassBuilder.CodeConsumer() {
                            @Override
                            public void accept(CodeBuilder code) {
                                code.ldcClass("NullTarget").areturn();
                            }
                        })
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "loadThrowing",
                        "()Ljava/lang/Object;", 2, 0, new ClassBuilder.CodeConsumer() {
                            @Override
                            public void accept(CodeBuilder code) {
                                code.ldcClass("ThrowingTarget").areturn();
                            }
                        });

        NullReturningLoader loader = new NullReturningLoader(Test.class.getClassLoader(), cb.build());
        Class<?> helper = Class.forName("CallerHelper", true, loader);

        try {
            helper.getMethod("loadNull").invoke(null);
            System.out.println("NULL_TARGET:UNEXPECTED_OK");
        } catch (java.lang.reflect.InvocationTargetException e) {
            System.out.println("NULL_TARGET:" + e.getCause().getClass().getName());
        }

        try {
            helper.getMethod("loadThrowing").invoke(null);
            System.out.println("THROW_TARGET:UNEXPECTED_OK");
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            System.out.println("THROW_TARGET:" + cause.getClass().getName() + ":" + cause.getMessage());
        }
    }
}
