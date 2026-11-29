import java.lang.invoke.*;
import support.*;
public class Test {
    static int staticInitCount;
    public static class LazyStaticTarget {
        public static int value = 123;
        static { staticInitCount++; }
        public static int read() { return value; }
    }
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        ClassBuilder cb = ClassBuilder.of("MethodHandleNoInit");
        int getMh = cb.cp().methodHandle(ClassBuilder.REF_getStatic, cb.cp().fieldRef("Test$LazyStaticTarget", "value", "I"));
        int callMh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test$LazyStaticTarget", "read", "()I"));
        cb.withMethod(flags, "getHandle", "()Ljava/lang/invoke/MethodHandle;", 1, 0, c -> c.ldc(getMh).areturn())
          .withMethod(flags, "callHandle", "()Ljava/lang/invoke/MethodHandle;", 1, 0, c -> c.ldc(callMh).areturn());
        Class<?> cls = new MemoryLoader().define("MethodHandleNoInit", cb.build());
        MethodHandle getter = (MethodHandle) cls.getMethod("getHandle").invoke(null);
        MethodHandle invoker = (MethodHandle) cls.getMethod("callHandle").invoke(null);
        if (staticInitCount != 0) throw new AssertionError("resolving static MH initialized class");
        if ((int) getter.invokeExact() != 123 || staticInitCount != 1 || (int) invoker.invokeExact() != 123) {
            throw new AssertionError("invoking static MH failed");
        }
        System.out.println("JVMS.5.4.3.5.INITIALIZATION passed");
    }
}
