import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_wide");
        okCb.withMethod(9, "ok", "()J", 2, 300, c -> { c.lconst(1L).u1(0xC4).u1(0x37).u2(290).u1(0xC4).u1(0x16).u2(290).lreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_wide", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Long)res)==1L)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_wide");
        badCb.withMethod(9, "bad", "()V", 2, 291, c -> { c.lconst(1L).u1(0xC4).u1(0x37).u2(290).returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_wide", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.WIDE");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.WIDE passed");
    }
}
