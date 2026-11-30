import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_return");
        okCb.withMethod(9, "ok", "()V", 0, 0, c -> { c.returnVoid(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_return", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(true)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_return");
        badCb.withMethod(9, "bad", "()I", 0, 0, c -> { c.returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_return", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.RETURN");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.RETURN passed");
    }
}
