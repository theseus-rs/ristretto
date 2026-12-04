import java.lang.invoke.MethodHandles;
import java.lang.reflect.InvocationTargetException;
import java.util.concurrent.atomic.AtomicInteger;
import support.*;

public class Test {
    public static final AtomicInteger failCalls = new AtomicInteger();

    public static Object bsmFail(MethodHandles.Lookup lookup, String name, Class<?> type) {
        failCalls.incrementAndGet();
        throw new IllegalStateException("condy-boom");
    }

    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("CondyFail").majorVersion(55).withDefaultConstructor();
        ClassBuilder.ConstantPool cp = cb.cp();
        int bsmRef = cp.methodRef("Test", "bsmFail", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)Ljava/lang/Object;");
        int bsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, bsmRef);
        int bsmIdx = cb.addBootstrapMethod(bsmMh);
        int dyn = cp.dynamic(bsmIdx, "broken", "Ljava/lang/Object;");

        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "load", "()Ljava/lang/Object;", 2, 0,
            c -> c.ldc(dyn).areturn());

        Class<?> cls = new MemoryLoader().define("CondyFail", cb.build());
        for (int i = 0; i < 3; i++) {
            try {
                cls.getMethod("load").invoke(null);
                throw new AssertionError("expected BootstrapMethodError on attempt " + i);
            } catch (InvocationTargetException e) {
                if (!(e.getCause() instanceof BootstrapMethodError)) {
                    throw new AssertionError("expected BootstrapMethodError, got " + e.getCause());
                }
            }
        }
        Checks.assertEquals(failCalls.get(), 1, "failed condy resolution must be cached per JVMS 5.4.3");
        System.out.println("JVMS.5.4.3.6.CONDY_ERROR_CACHING passed");
    }
}
