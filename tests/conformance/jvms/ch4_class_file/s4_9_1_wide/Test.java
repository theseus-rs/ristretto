import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // goto +4 targets byte 4, which is the embedded opcode (0x15) after wide (0xC4 at byte 3)
        byte[] bytes = ClassBuilder.of("BranchIntoWide").majorVersion(49)
            .withMethodRawCode(9, "bad", "()I", 1, 300, new byte[]{
                (byte)0xA7, 0x00, 0x04, (byte)0xC4, 0x15, 0x01, 0x00, (byte)0xAC}).build();
        try {
            Class<?> cls = new MemoryLoader().define("BranchIntoWide", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.WIDE passed");
    }
}
