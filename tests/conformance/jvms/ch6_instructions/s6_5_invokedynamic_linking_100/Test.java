import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite failBsm(MethodHandles.Lookup l, String n, MethodType t) {
        throw new IllegalStateException("bsm-err");
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("IndyLinkFail");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "failBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int indy = cb.cp().invokeDynamic(cb.addBootstrapMethod(mh), "x", "()V");
        cb.withMethod(9, "run", "()V", 1, 0, c -> c.invokedynamic(indy).returnVoid());
        Class<?> cls = new MemoryLoader().define("IndyLinkFail", cb.build());
        try {
            cls.getMethod("run").invoke(null);
            throw new AssertionError("expected BootstrapMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof BootstrapMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEDYNAMIC.LINKING-100 passed");
    }
}
