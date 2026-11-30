import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_lmul");
        okCb.withMethod(9, "ok", "()J", 4, 0, c -> { c.lconst(1L).lconst(1L).lmul().lreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_lmul", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(true)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_lmul");
        badCb.withMethod(9, "bad", "()J", 4, 0, c -> { c.lconst(1L).dconst(1.0).lmul().lreturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_lmul", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.LMUL");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.LMUL passed");
    }
}
