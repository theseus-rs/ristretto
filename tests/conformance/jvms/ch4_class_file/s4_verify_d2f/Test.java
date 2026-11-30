import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_d2f");
        okCb.withMethod(9, "ok", "()F", 2, 0, c -> { c.dconst(3.0).d2f().freturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_d2f", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Float)res)==3.0f)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_d2f");
        badCb.withMethod(9, "bad", "()F", 2, 0, c -> { c.lconst(3L).d2f().freturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_d2f", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.D2F");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.D2F passed");
    }
}
