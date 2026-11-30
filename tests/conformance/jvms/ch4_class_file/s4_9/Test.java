import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // goto +1 targets the operand byte of goto itself (mid-instruction)!
        byte[] bytes = ClassBuilder.of("MidBranch").majorVersion(49)
            .withMethodRawCode(9, "bad", "()V", 1, 0, new byte[]{(byte)0xA7, 0x00, 0x01, (byte)0xB1}).build();
        try {
            Class<?> cls = new MemoryLoader().define("MidBranch", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9 passed");
    }
}
