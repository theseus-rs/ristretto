import support.*;
public class Test {
    public static int verifiedSideEffects;
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("InvalidBytecode")
            .withMethod(ClassBuilder.ACC_STATIC, "<clinit>", "()V", 2, 0,
                c -> c.getstatic("Test", "verifiedSideEffects", "I").iconst(1).iadd()
                      .putstatic("Test", "verifiedSideEffects", "I").returnVoid())
            .withMethod(flags, "bad", "()Ljava/lang/Object;", 2, 0,
                c -> c.getstatic("Test", "verifiedSideEffects", "I").iconst(1).iadd()
                      .putstatic("Test", "verifiedSideEffects", "I").iconst(1).areturn())
            .build();
        try {
            Class<?> cls = new MemoryLoader().define("InvalidBytecode", bytes);
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode executed");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        if (verifiedSideEffects != 0) throw new AssertionError("side effects before verify");
        System.out.println("JVMS.5.4.1 passed");
    }
}
