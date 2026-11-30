import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // Store alias of uninitialized object in local 0, call <init> on stack copy, then return local 0 (now initialized!).
        ClassBuilder cb = ClassBuilder.of("InitAliasOk")
            .withMethod(9, "make", "()Ljava/lang/Object;", 2, 1, c -> c
                .newObject("java/lang/Object").dup().astore(0)
                .invokespecial("java/lang/Object", "<init>", "()V")
                .aload(0).areturn());
        Object obj = new MemoryLoader().define("InitAliasOk", cb.build()).getMethod("make").invoke(null);
        if (obj == null || obj.getClass() != Object.class) throw new AssertionError("init alias");
        System.out.println("JVMS.4.10.1.9.INIT_ALIAS passed");
    }
}
