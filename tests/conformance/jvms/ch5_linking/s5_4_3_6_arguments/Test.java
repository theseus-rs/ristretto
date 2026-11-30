import java.lang.invoke.*;
import support.*;
public class Test {
    public static CallSite argBsm(MethodHandles.Lookup l, String name, MethodType type, String s, int i, Class<?> c) {
        return new ConstantCallSite(MethodHandles.constant(String.class, name + ":" + s + ":" + i + ":" + c.getSimpleName()));
    }
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("BsmStaticArgs");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "argBsm",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;ILjava/lang/Class;)Ljava/lang/invoke/CallSite;"));
        int bsm = cb.addBootstrapMethod(mh, cb.cp().string("val"), cb.cp().integer(99), cb.cp().classInfo("java/lang/String"));
        int indy = cb.cp().invokeDynamic(bsm, "tag", "()Ljava/lang/String;");
        cb.withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "run", "()Ljava/lang/String;", 1, 0,
            c -> c.invokedynamic(indy).areturn());
        Class<?> cls = new MemoryLoader().define("BsmStaticArgs", cb.build());
        String res = (String) cls.getMethod("run").invoke(null);
        if (!"tag:val:99:String".equals(res)) throw new AssertionError("static args: " + res);
        System.out.println("JVMS.5.4.3.6.ARGUMENTS passed");
    }
}
