import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Valid branch target at exact instruction boundary passes; target 1 byte past boundary fails VerifyError.
        ClassBuilder ok = ClassBuilder.of("ExactTarget");
        ok.withMethod(9, "ok", "(I)I", 1, 1, c -> {
            CodeBuilder.Label t = c.newLabel();
            c.sameFrames(t);
            c.iload(0).ifeq(t).bipush(10).ireturn().label(t).bipush(20).ireturn();
        });
        if ((Integer) new MemoryLoader().define("ExactTarget", ok.build()).getMethod("ok", int.class).invoke(null, 0) != 20) {
            throw new AssertionError();
        }
        // Misaligned target into operand of bipush
        byte[] bad = ClassBuilder.of("MisalignedTarget").majorVersion(49)
            .withMethodRawCode(9, "bad", "()I", 1, 0, new byte[]{
                (byte)0xA7, 0x00, 0x04, // goto pc=4 (operand of bipush at pc=3!)
                0x10, 0x05,             // bipush 5
                (byte)0xAC}).build();
        try {
            new MemoryLoader().define("MisalignedTarget", bad).getMethod("bad").invoke(null);
            throw new AssertionError("misaligned branch accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.3 passed");
    }
}
