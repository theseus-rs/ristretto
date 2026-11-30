import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Execution falls off the end of code array (just nop, no return)
        byte[] bytes = ClassBuilder.of("FallOffEnd")
            .withMethod(9, "bad", "()V", 0, 0, c -> c.nop()).build();
        try {
            Class<?> cls = new MemoryLoader().define("FallOffEnd", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.2 passed");
    }
}
