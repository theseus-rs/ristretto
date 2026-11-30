import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // max_stack = 1, but pushes 2 ints before iadd -> stack overflow at verification
        byte[] bytes = ClassBuilder.of("StackOverflowVerify")
            .withMethod(9, "bad", "()I", 1, 0, c -> c.iconst(1).iconst(2).iadd().ireturn()).build();
        try {
            Class<?> cls = new MemoryLoader().define("StackOverflowVerify", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.2.STACK passed");
    }
}
