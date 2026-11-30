import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_dup2_x2");
        okCb.withMethod(9, "ok", "()J", 6, 0, c -> { c.lconst(1L).lconst(1L).dup2X2().ladd().ladd().lreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_dup2_x2", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Long)res)==3L)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_dup2_x2");
        badCb.withMethod(9, "bad", "()V", 7, 0, c -> { c.iconst(1).lconst(1L).iconst(2).dup2X2().pop2().pop2().pop2().returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_dup2_x2", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.DUP2_X2");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.DUP2_X2 passed");
    }
}
