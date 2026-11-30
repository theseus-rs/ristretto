import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] hostBytes = ClassBuilder.of("p1/CrossHost").majorVersion(55)
            .withNestMembers("p2/CrossMember")
            .withMethod(ClassBuilder.ACC_PRIVATE | ClassBuilder.ACC_STATIC, "secret", "()I", 1, 0, c -> c.bipush(9).ireturn()).build();
        byte[] memBytes = ClassBuilder.of("p2/CrossMember").majorVersion(55)
            .withNestHost("p1/CrossHost")
            .withMethod(9, "call", "()I", 1, 0, c -> c.invokestatic("p1/CrossHost", "secret", "()I").ireturn()).build();
        MemoryLoader loader = new MemoryLoader();
        loader.put("p1.CrossHost", hostBytes).put("p2.CrossMember", memBytes);
        Class<?> mem = loader.loadClass("p2.CrossMember");
        try {
            mem.getMethod("call").invoke(null);
            throw new AssertionError("cross-package nest claim granted private access");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.4.7.29 passed");
    }
}
