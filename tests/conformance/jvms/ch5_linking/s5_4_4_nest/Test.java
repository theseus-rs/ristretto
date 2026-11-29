import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] hostBytes = ClassBuilder.of("NestHostA")
            .majorVersion(55)
            .withNestMembers("NestMateB")
            .withMethod(ClassBuilder.ACC_PRIVATE | ClassBuilder.ACC_STATIC, "secret", "()I", 1, 0,
                c -> c.bipush(55).ireturn())
            .build();
        byte[] mateBytes = ClassBuilder.of("NestMateB")
            .majorVersion(55)
            .withNestHost("NestHostA")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "read", "()I", 1, 0,
                c -> c.invokestatic("NestHostA", "secret", "()I").ireturn())
            .build();
        byte[] outsiderBytes = ClassBuilder.of("NestOutsider")
            .majorVersion(55)
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "read", "()I", 1, 0,
                c -> c.invokestatic("NestHostA", "secret", "()I").ireturn())
            .build();
        MemoryLoader loader = new MemoryLoader();
        loader.put("NestHostA", hostBytes).put("NestMateB", mateBytes).put("NestOutsider", outsiderBytes);
        Class<?> mate = loader.loadClass("NestMateB");
        Class<?> outsider = loader.loadClass("NestOutsider");
        if ((Integer) mate.getMethod("read").invoke(null) != 55) throw new AssertionError("nestmate private access");
        try {
            outsider.getMethod("read").invoke(null);
            throw new AssertionError("outsider accessed private member");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.4.NEST passed");
    }
}
