import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_lstore");
        okCb.withMethod(9, "ok", "()J", 2, 6, c -> { c.lconst(1L).u1(55).u1(4).u1(22).u1(4).lreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_lstore", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Long)res)==1L)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_lstore");
        badCb.withMethod(9, "bad", "()V", 2, 6, c -> { c.dconst(1.0).u1(55).u1(4).returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_lstore", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.LSTORE");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.LSTORE passed");
    }
}
