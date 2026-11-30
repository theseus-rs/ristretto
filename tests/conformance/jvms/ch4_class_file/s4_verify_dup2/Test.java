import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_dup2");
        okCb.withMethod(9, "ok", "()J", 4, 0, c -> { c.lconst(1L).dup2().ladd().lreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_dup2", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Long)res)==2L)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_dup2");
        badCb.withMethod(9, "bad", "()V", 5, 0, c -> { c.lconst(1L).iconst(1).dup2().pop2().pop().pop2().returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_dup2", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.DUP2");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.DUP2 passed");
    }
}
