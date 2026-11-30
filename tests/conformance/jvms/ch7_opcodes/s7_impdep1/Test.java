import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("OpImpdep1").withMethod(9, "run", "()V", 1, 0, c -> c.u1(0xFE).returnVoid()).build();
        try {
            Class<?> cls = new MemoryLoader().define("OpImpdep1", bytes);
            cls.getMethod("run").invoke(null);
            throw new AssertionError("0xFE impdep1 accepted");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.7.IMPDEP1 passed");
    }
}
