import java.lang.invoke.*;
import support.*;
public class Test {
    public static long failCondy(MethodHandles.Lookup l, String name, Class<?> type) {
        throw new IllegalStateException("condy-fail");
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("Ldc2WCondyFail").majorVersion(55);
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "failCondy",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)J"));
        int dyn = cb.cp().dynamic(cb.addBootstrapMethod(mh), "x", "J");
        cb.withMethod(9, "run", "()J", 2, 0, c -> c.ldc2w(dyn).lreturn());
        try {
            new MemoryLoader().define("Ldc2WCondyFail", cb.build()).getMethod("run").invoke(null);
            throw new AssertionError("expected BootstrapMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof BootstrapMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.LDC2_W.LINKING-100 passed");
    }
}
