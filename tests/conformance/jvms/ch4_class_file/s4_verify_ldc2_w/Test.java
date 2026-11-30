import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_ldc2_w");
        okCb.withMethod(9, "ok", "()J", 2, 0, c -> { c.u1(0x14).u2(c.cp().longVal(789L)).lreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_ldc2_w", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Long)res)==789L)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_ldc2_w");
        badCb.withMethod(9, "bad", "()I", 2, 0, c -> { c.u1(0x14).u2(c.cp().integer(1)).ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_ldc2_w", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.LDC2_W");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.LDC2_W passed");
    }
}
