import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite nullBsm(MethodHandles.Lookup l, String name, MethodType type) { return null; }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("NullSiteIndy");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "nullBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int indy = cb.cp().invokeDynamic(cb.addBootstrapMethod(mh), "go", "()V");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()V", 1, 0,
            c -> c.invokedynamic(indy).returnVoid());
        Class<?> cls = new MemoryLoader().define("NullSiteIndy", cb.build());
        try {
            cls.getMethod("run").invoke(null);
            throw new AssertionError("null CallSite succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof BootstrapMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.6.NULL_SITE passed");
    }
}
