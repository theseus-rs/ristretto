import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("OpImpdep2").withMethod(9, "run", "()V", 1, 0, c -> c.u1(0xFF).returnVoid()).build();
        try {
            Class<?> cls = new MemoryLoader().define("OpImpdep2", bytes);
            cls.getMethod("run").invoke(null);
            throw new AssertionError("0xFF impdep2 accepted");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.7.IMPDEP2 passed");
    }
}
