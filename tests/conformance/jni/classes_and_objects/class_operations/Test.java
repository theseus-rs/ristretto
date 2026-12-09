import java.lang.reflect.Method;
import support.ClassBuilder;

public class Test {
    static {
        System.loadLibrary("jni_cls");
    }

    public static class Base {}
    public static class Sub extends Base implements Runnable {
        public void run() {}
    }

    private static native Class<?> findByName(String name);
    private static native Class<?> superclassOf(Class<?> c);
    private static native boolean isAssignable(Class<?> sub, Class<?> sup);
    private static native Class<?> defineFromBytes(String name, ClassLoader loader, byte[] bytecode);

    public static void main(String[] args) throws Exception {
        System.out.println("FIND_STR:" + findByName("java/lang/String").getName());
        System.out.println("FIND_ARR:" + findByName("[I").getName());
        try {
            findByName("no/such/MissingClass");
            System.out.println("FIND_MISSING:UNEXPECTED_OK");
        } catch (NoClassDefFoundError e) {
            System.out.println("FIND_MISSING:NCDFE");
        }

        System.out.println("SUPER_SUB:" + superclassOf(Sub.class).getName());
        System.out.println("SUPER_OBJ:" + superclassOf(Object.class));
        System.out.println("SUPER_IFACE:" + superclassOf(Runnable.class));
        System.out.println("SUPER_ARR:" + superclassOf(int[].class).getName());

        System.out.println("ASSIGN_SUB_BASE:" + isAssignable(Sub.class, Base.class));
        System.out.println("ASSIGN_BASE_SUB:" + isAssignable(Base.class, Sub.class));
        System.out.println("ASSIGN_SUB_RUN:" + isAssignable(Sub.class, Runnable.class));
        System.out.println("ASSIGN_SAME:" + isAssignable(Base.class, Base.class));

        byte[] dynBytes = ClassBuilder.of("DynJniClass")
            .withDefaultConstructor()
            .withMethod(
                ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC,
                "answer",
                "()I",
                2,
                0,
                c -> c.bipush(42).ireturn()
            )
            .build();
        ClassLoader custom = new ClassLoader(Test.class.getClassLoader()) {};
        Class<?> dyn = defineFromBytes("DynJniClass", custom, dynBytes);
        Method answer = dyn.getDeclaredMethod("answer");
        System.out.println("DEFINE_NAME:" + dyn.getName());
        System.out.println("DEFINE_LOADER_SAME:" + (dyn.getClassLoader() == custom));
        System.out.println("DEFINE_ANSWER:" + answer.invoke(null));
    }
}
