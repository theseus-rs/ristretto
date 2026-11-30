import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // max_locals = 2 -> lstore 1 needs slots 1 and 2 (slot 2 is out of bounds)
        byte[] bytes = ClassBuilder.of("WideLocalOob")
            .withMethod(9, "bad", "()V", 2, 2, c -> c.lconst(1L).lstore(1).returnVoid()).build();
        try {
            Class<?> cls = new MemoryLoader().define("WideLocalOob", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.LOCAL_LIMIT passed");
    }
}
