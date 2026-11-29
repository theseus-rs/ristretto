import support.*;
public class Test {
    public static int brokenInits;
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("LazyLinkage")
            .withMethod(flags, "healthy", "()I", 1, 0, c -> c.bipush(7).ireturn())
            .withMethod(flags, "broken", "()Ljava/lang/Object;", 2, 0,
                c -> c.newObject("DoesNotExistLinkageTarget").dup()
                      .invokespecial("DoesNotExistLinkageTarget", "<init>", "()V").areturn())
            .withMethod(ClassBuilder.ACC_STATIC, "<clinit>", "()V", 2, 0,
                c -> c.getstatic("Test", "brokenInits", "I").iconst(1).iadd()
                      .putstatic("Test", "brokenInits", "I").returnVoid())
            .build();
        Class<?> cls = new MemoryLoader().define("LazyLinkage", bytes);
        int ok = (Integer) cls.getMethod("healthy").invoke(null);
        if (ok != 7 || brokenInits != 1) throw new AssertionError("healthy failed");
        try {
            cls.getMethod("broken").invoke(null);
            throw new AssertionError("broken succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4 passed");
    }
}
