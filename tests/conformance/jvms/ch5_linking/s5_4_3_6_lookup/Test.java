import java.lang.invoke.*;
import support.*;
public class Test {
    static Class<?> seenLookupClass;
    public static CallSite lookupBsm(MethodHandles.Lookup l, String name, MethodType type) {
        seenLookupClass = l.lookupClass();
        return new ConstantCallSite(MethodHandles.constant(int.class, 7));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("LookupSiteOwner");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "lookupBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;"));
        int bsm = cb.addBootstrapMethod(mh);
        int indy = cb.cp().invokeDynamic(bsm, "go", "()I");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()I", 1, 0,
            c -> c.invokedynamic(indy).ireturn());
        Class<?> cls = new MemoryLoader().define("LookupSiteOwner", cb.build());
        int v = (Integer) cls.getMethod("run").invoke(null);
        if (v != 7 || seenLookupClass != cls) throw new AssertionError("lookup class mismatch: " + seenLookupClass);
        System.out.println("JVMS.5.4.3.6.LOOKUP passed");
    }
}
