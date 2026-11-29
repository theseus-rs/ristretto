import java.lang.invoke.*;
import support.*;
public class Test {
    public static int sample() { return 42; }
    static MethodHandle seenA, seenB;
    public static CallSite bsm(MethodHandles.Lookup l, String name, MethodType type, MethodHandle mh) {
        if ("a".equals(name)) seenA = mh; else seenB = mh;
        return new ConstantCallSite(mh);
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("RtCpIdentity").majorVersion(52);
        ClassBuilder.ConstantPool cp = cb.cp();
        int bsmMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, cp.methodRef("Test", "bsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;)Ljava/lang/invoke/CallSite;"));
        int targetMh = cp.methodHandle(ClassBuilder.REF_invokeStatic, cp.methodRef("Test", "sample", "()I"));
        int bsmIdx = cb.addBootstrapMethod(bsmMh, targetMh);
        int indyA = cp.invokeDynamic(bsmIdx, "a", "()I");
        int indyB = cp.invokeDynamic(bsmIdx, "b", "()I");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()I", 2, 0,
            c -> c.invokedynamic(indyA).invokedynamic(indyB).iadd().ireturn());
        Class<?> cls = new MemoryLoader().define("RtCpIdentity", cb.build());
        int sum = (Integer) cls.getMethod("run").invoke(null);
        if (sum != 84 || seenA == null || seenA != seenB) throw new AssertionError("constant pool identity");
        System.out.println("JVMS.5.1 passed");
    }
}
