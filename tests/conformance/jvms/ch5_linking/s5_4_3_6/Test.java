import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite wrongTypeBsm(MethodHandles.Lookup l, String name, MethodType type) {
        return new ConstantCallSite(MethodHandles.constant(String.class, "wrong"));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("WrongTargetSite");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "wrongTypeBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int bsm = cb.addBootstrapMethod(mh);
        int indy = cb.cp().invokeDynamic(bsm, "go", "()I");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()I", 1, 0,
            c -> c.invokedynamic(indy).ireturn());
        Class<?> cls = new MemoryLoader().define("WrongTargetSite", cb.build());
        try {
            cls.getMethod("run").invoke(null);
            throw new AssertionError("wrong target CallSite succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof BootstrapMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.6 passed");
    }
}
