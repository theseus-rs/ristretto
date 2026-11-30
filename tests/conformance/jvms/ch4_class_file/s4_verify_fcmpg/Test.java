import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_fcmpg");
        okCb.withMethod(9, "ok", "()I", 2, 0, c -> { c.fconst(1.0f).fconst(1.0f).fcmpg().ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_fcmpg", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==0)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_fcmpg");
        badCb.withMethod(9, "bad", "()I", 2, 0, c -> { c.fconst(1.0f).iconst(1).fcmpg().ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_fcmpg", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.FCMPG");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.FCMPG passed");
    }
}
