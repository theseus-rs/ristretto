import support.*;
import java.lang.invoke.*;
public class Test {
    public static int bsmConst(MethodHandles.Lookup l, String name, Class<?> type) { return 77; }
    public static CallSite bsmIndy(MethodHandles.Lookup l, String name, MethodType mt) {
        return new ConstantCallSite(MethodHandles.constant(int.class, 88));
    }
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("DynAndIndy").majorVersion(55);
        int mhConst = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic,
            cb.cp().methodRef("Test", "bsmConst", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/Class;)I"));
        int mhIndy = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic,
            cb.cp().methodRef("Test", "bsmIndy", "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int b0 = cb.addBootstrapMethod(mhConst);
        int b1 = cb.addBootstrapMethod(mhIndy);
        int dynIdx = cb.cp().dynamic(b0, "c", "I");
        int indyIdx = cb.cp().invokeDynamic(b1, "call", "()I");
        cb.withMethod(9, "run", "()I", 2, 0, c -> c.ldc(dynIdx).invokedynamic(indyIdx).iadd().ireturn());
        Class<?> cls = new MemoryLoader().define("DynAndIndy", cb.build());
        if ((Integer) cls.getMethod("run").invoke(null) != 165) throw new AssertionError("dyn+indy");
        System.out.println("JVMS.4.4.10 passed");
    }
}
