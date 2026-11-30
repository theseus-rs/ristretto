import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_daload");
        okCb.withMethod(9, "ok", "([D)D", 4, 1, c -> { c.aload(0).iconst(0); c.dconst(1.0); c.dastore().aload(0).iconst(0).daload().dreturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_daload", okCb.build());
        Object res = okCls.getMethod("ok", double[].class).invoke(null, new double[1]);
        if (!(((Double)res)==1.0)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_daload");
        badCb.withMethod(9, "bad", "()D", 3, 0, c -> { c.iconst(1).iconst(0).daload().dreturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_daload", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.DALOAD");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.DALOAD passed");
    }
}
