import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite bsm(MethodHandles.Lookup l, String name, MethodType type, String tag, int n) {
        return new ConstantCallSite(MethodHandles.constant(String.class, tag + ":" + n));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("BsmAttrHolder").majorVersion(52);
        ClassBuilder.ConstantPool cp = cb.cp();
        int bsmRef = cp.methodRef("Test", "bsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;I)Ljava/lang/invoke/CallSite;");
        int bsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, bsmRef);
        int bsmIdx = cb.addBootstrapMethod(bsmMh, cp.string("ok"), cp.integer(7));
        int indy = cp.invokeDynamic(bsmIdx, "call", "()Ljava/lang/String;");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()Ljava/lang/String;", 2, 0,
            c -> c.invokedynamic(indy).areturn());
        Class<?> cls = new MemoryLoader().define("BsmAttrHolder", cb.build());
        String res = (String) cls.getMethod("run").invoke(null);
        if (!"ok:7".equals(res)) throw new AssertionError("BootstrapMethods: " + res);
        System.out.println("JVMS.4.7.23 passed");
    }
}
