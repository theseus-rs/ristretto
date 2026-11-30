import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_dup_x1");
        okCb.withMethod(9, "ok", "()I", 3, 0, c -> { c.iconst(1).iconst(2).dupX1().iadd().iadd().ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_dup_x1", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==5)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_dup_x1");
        badCb.withMethod(9, "bad", "()V", 4, 0, c -> { c.lconst(1L).iconst(2).dupX1().pop().pop2().pop().returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_dup_x1", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.DUP_X1");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.DUP_X1 passed");
    }
}
