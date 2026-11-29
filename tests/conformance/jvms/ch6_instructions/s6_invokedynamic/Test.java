import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite bsm(MethodHandles.Lookup l, String n, MethodType t) {
        return new ConstantCallSite(MethodHandles.constant(int.class, 88));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("OpInvokedynamic");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "bsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int indy = cb.cp().invokeDynamic(cb.addBootstrapMethod(mh), "go", "()I");
        cb.withMethod(9, "run", "()I", 1, 0, c -> c.invokedynamic(indy).ireturn());
        Class<?> cls = new MemoryLoader().define("OpInvokedynamic", cb.build());
        if ((Integer) cls.getMethod("run").invoke(null) != 88) throw new AssertionError("JVMS.6.INVOKEDYNAMIC");
        System.out.println("JVMS.6.INVOKEDYNAMIC passed");
    }
}
