import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("OpUnassigned").withMethod(9, "run", "()V", 1, 0, c -> c.u1(0xCB).returnVoid()).build();
        try {
            Class<?> cls = new MemoryLoader().define("OpUnassigned", bytes);
            cls.getMethod("run").invoke(null);
            throw new AssertionError("unassigned opcode 0xCB accepted");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.7.UNASSIGNED passed");
    }
}
