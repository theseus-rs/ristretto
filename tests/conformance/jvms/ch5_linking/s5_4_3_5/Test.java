import java.lang.invoke.*;
import support.*;
public class Test {
    private static void secret() {}
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("InaccessibleMh");
        int ref = cb.cp().methodRef("Test", "secret", "()V");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, ref);
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "load", "()Ljava/lang/invoke/MethodHandle;", 1, 0,
            c -> c.ldc(mh).areturn());
        Class<?> cls = new MemoryLoader().define("InaccessibleMh", cb.build());
        try {
            cls.getMethod("load").invoke(null);
            throw new AssertionError("inaccessible MethodHandle resolved");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.5 passed");
    }
}
