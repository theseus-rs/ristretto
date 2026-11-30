import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Host does NOT list UnackMember in NestMembers -> private call from UnackMember must fail!
        byte[] hostBytes = ClassBuilder.of("NHost").majorVersion(55)
            .withMethod(ClassBuilder.ACC_PRIVATE | ClassBuilder.ACC_STATIC, "secret", "()I", 1, 0, c -> c.bipush(42).ireturn()).build();
        byte[] memBytes = ClassBuilder.of("UnackMember").majorVersion(55)
            .withNestHost("NHost")
            .withMethod(9, "call", "()I", 1, 0, c -> c.invokestatic("NHost", "secret", "()I").ireturn()).build();
        MemoryLoader loader = new MemoryLoader();
        loader.put("NHost", hostBytes).put("UnackMember", memBytes);
        Class<?> mem = loader.loadClass("UnackMember");
        try {
            mem.getMethod("call").invoke(null);
            throw new AssertionError("unacknowledged nest member accessed private method");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.4.7.28 passed");
    }
}
