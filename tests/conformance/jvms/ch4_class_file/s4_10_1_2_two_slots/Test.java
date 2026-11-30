import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Two ints on stack cannot substitute for one long in lreturn
        byte[] bytes = ClassBuilder.of("TwoIntsNotLong")
            .withMethod(9, "bad", "()J", 2, 0, c -> c.iconst(1).iconst(2).lreturn()).build();
        try {
            Class<?> cls = new MemoryLoader().define("TwoIntsNotLong", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.2.TWO_SLOTS passed");
    }
}
