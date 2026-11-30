import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_iinc");
        okCb.withMethod(9, "ok", "()I", 1, 1, c -> { c.iconst(4).istore(0).iinc(0, 1).iload(0).ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_iinc", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==5)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_iinc");
        badCb.withMethod(9, "bad", "()V", 1, 1, c -> { c.fconst(1.0f).fstore(0).iinc(0, 1).returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_iinc", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.IINC");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.IINC passed");
    }
}
