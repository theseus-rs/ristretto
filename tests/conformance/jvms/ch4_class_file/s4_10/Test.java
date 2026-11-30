import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("VerifyFailsBeforeExec")
            .withMethod(9, "bad", "()I", 1, 0, c -> c.aconstNull().ireturn()).build();
        try {
            Class<?> cls = new MemoryLoader().define("VerifyFailsBeforeExec", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10 passed");
    }
}
