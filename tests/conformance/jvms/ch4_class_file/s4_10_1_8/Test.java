import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Cross-package subclass calling protected method on base reference (not subclass receiver) -> VerifyError!
        byte[] base = ClassBuilder.of("p1/ProtBase").withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PROTECTED, "prot", "()I", 1, 1, c -> c.iconst(1).ireturn()).build();
        byte[] sub = ClassBuilder.of("p2/ProtSub").superClass("p1/ProtBase")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("p1/ProtBase", "<init>", "()V").returnVoid())
            .withMethod(ClassBuilder.ACC_PUBLIC, "bad", "(Lp1/ProtBase;)I", 1, 2,
                c -> c.aload(1).invokevirtual("p1/ProtBase", "prot", "()I").ireturn()).build();
        MemoryLoader loader = new MemoryLoader().put("p1.ProtBase", base).put("p2.ProtSub", sub);
        try {
            Class<?> c = loader.loadClass("p2.ProtSub");
            c.getConstructor().newInstance();
            throw new AssertionError("cross-package protected call on base receiver verified");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.8 passed");
    }
}
