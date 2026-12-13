import java.util.HashMap;
import java.util.Map;
import support.ClassBuilder;

public class Test {
    static final class ChildFirstLoader extends ClassLoader {
        private final Map<String, byte[]> classes = new HashMap<>();

        ChildFirstLoader(ClassLoader parent) {
            super(parent);
        }

        ChildFirstLoader with(String name, byte[] bytes) {
            classes.put(name, bytes);
            return this;
        }

        @Override
        protected Class<?> loadClass(String name, boolean resolve) throws ClassNotFoundException {
            byte[] bytes = classes.get(name);
            if (bytes != null) {
                Class<?> c = findLoadedClass(name);
                if (c == null) {
                    c = defineClass(name, bytes, 0, bytes.length);
                }
                if (resolve) {
                    resolveClass(c);
                }
                return c;
            }
            return super.loadClass(name, resolve);
        }
    }

    private static String invoke(ClassLoader loader, String className, String methodName, Class<?>[] paramTypes, Object... args) {
        try {
            Class<?> cls = loader.loadClass(className);
            cls.getMethod(methodName, paramTypes).invoke(null, args);
            return "OK";
        } catch (LinkageError e) {
            return "LinkageError";
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            return (cause instanceof LinkageError) ? "LinkageError" : cause.getClass().getName();
        } catch (Throwable t) {
            return t.getClass().getName();
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] tokenBytes = ClassBuilder.of("Token")
                .version(52, 0)
                .withDefaultConstructor()
                .build();

        byte[] holderBytes = ClassBuilder.of("FieldHolder")
                .version(52, 0)
                .withDefaultConstructor()
                .withField(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "staticTok", "LToken;")
                .withField(ClassBuilder.ACC_PUBLIC, "instanceTok", "LToken;")
                .build();

        byte[] getStaticBytes = ClassBuilder.of("GetStaticReader")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()Ljava/lang/Object;", 1, 0, c -> c
                        .getstatic("FieldHolder", "staticTok", "LToken;")
                        .areturn())
                .build();

        byte[] putStaticBytes = ClassBuilder.of("PutStaticWriter")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()V", 1, 0, c -> c
                        .aconstNull()
                        .putstatic("FieldHolder", "staticTok", "LToken;")
                        .returnVoid())
                .build();

        byte[] getFieldBytes = ClassBuilder.of("GetFieldReader")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "(Ljava/lang/Object;)Ljava/lang/Object;", 1, 1, c -> c
                        .aload(0)
                        .checkcast("FieldHolder")
                        .getfield("FieldHolder", "instanceTok", "LToken;")
                        .areturn())
                .build();

        byte[] putFieldBytes = ClassBuilder.of("PutFieldWriter")
                .version(52, 0)
                .withDefaultConstructor()
                .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "(Ljava/lang/Object;)V", 2, 1, c -> c
                        .aload(0)
                        .checkcast("FieldHolder")
                        .aconstNull()
                        .putfield("FieldHolder", "instanceTok", "LToken;")
                        .returnVoid())
                .build();

        ChildFirstLoader parentLoader = new ChildFirstLoader(Test.class.getClassLoader())
                .with("Token", tokenBytes)
                .with("FieldHolder", holderBytes);

        ChildFirstLoader conflictingChild = new ChildFirstLoader(parentLoader)
                .with("Token", tokenBytes)
                .with("GetStaticReader", getStaticBytes)
                .with("PutStaticWriter", putStaticBytes)
                .with("GetFieldReader", getFieldBytes)
                .with("PutFieldWriter", putFieldBytes);

        ChildFirstLoader compatibleChild = new ChildFirstLoader(parentLoader)
                .with("GetStaticReader", getStaticBytes)
                .with("PutStaticWriter", putStaticBytes)
                .with("GetFieldReader", getFieldBytes)
                .with("PutFieldWriter", putFieldBytes);

        // Pre-load distinct Token classes in parentLoader and conflictingChild
        Class<?> parentToken = parentLoader.loadClass("Token");
        Class<?> childToken = conflictingChild.loadClass("Token");
        System.out.println("DISTINCT_TOKENS:" + (parentToken != childToken));

        Class<?> holderCls = parentLoader.loadClass("FieldHolder");
        Object holder = holderCls.getDeclaredConstructor().newInstance();

        System.out.println("CONFLICT_GETSTATIC:" + invoke(conflictingChild, "GetStaticReader", "run", new Class<?>[0]));
        System.out.println("CONFLICT_PUTSTATIC:" + invoke(conflictingChild, "PutStaticWriter", "run", new Class<?>[0]));
        System.out.println("CONFLICT_GETFIELD:" + invoke(conflictingChild, "GetFieldReader", "run", new Class<?>[] { Object.class }, holder));
        System.out.println("CONFLICT_PUTFIELD:" + invoke(conflictingChild, "PutFieldWriter", "run", new Class<?>[] { Object.class }, holder));

        System.out.println("COMPAT_GETSTATIC:" + invoke(compatibleChild, "GetStaticReader", "run", new Class<?>[0]));
        System.out.println("COMPAT_PUTSTATIC:" + invoke(compatibleChild, "PutStaticWriter", "run", new Class<?>[0]));
        System.out.println("COMPAT_GETFIELD:" + invoke(compatibleChild, "GetFieldReader", "run", new Class<?>[] { Object.class }, holder));
        System.out.println("COMPAT_PUTFIELD:" + invoke(compatibleChild, "PutFieldWriter", "run", new Class<?>[] { Object.class }, holder));
    }
}
