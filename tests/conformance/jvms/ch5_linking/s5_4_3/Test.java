import java.lang.invoke.*;
import support.*;
public class Test {
    static int calls;
    public static CallSite failBsm(MethodHandles.Lookup l, String name, MethodType type) {
        calls++;
        throw new IllegalStateException("bsm-fail");
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("RepeatFailIndy");
        ClassBuilder.ConstantPool cp = cb.cp();
        int mh = cp.methodHandle(ClassBuilder.REF_invokeStatic, cp.methodRef("Test", "failBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int bsm = cb.addBootstrapMethod(mh);
        int indy = cp.invokeDynamic(bsm, "go", "()V");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()V", 1, 0,
            c -> c.invokedynamic(indy).returnVoid());
        Class<?> cls = new MemoryLoader().define("RepeatFailIndy", cb.build());
        for (int i = 0; i < 2; i++) {
            try {
                cls.getMethod("run").invoke(null);
                throw new AssertionError("expected BootstrapMethodError");
            } catch (java.lang.reflect.InvocationTargetException e) {
                if (!(e.getCause() instanceof BootstrapMethodError)) throw e.getCause();
            }
        }
        System.out.println("JVMS.5.4.3 passed");
    }
}
