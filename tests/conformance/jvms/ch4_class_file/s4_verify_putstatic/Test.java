import support.*;
public class Test {
    public static class H { public static int sf = 7; public int f = 9; public static int sm(int x) { return x + 1; } public int im(int x) { return x + 2; } }
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_putstatic");
        okCb.withMethod(9, "ok", "()I", 1, 0, c -> { c.iconst(8).putstatic("Test$H", "sf", "I").getstatic("Test$H", "sf", "I").ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_putstatic", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==8)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_putstatic");
        badCb.withMethod(9, "bad", "()V", 1, 0, c -> { c.aconstNull().putstatic("Test$H", "sf", "I").returnVoid(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_putstatic", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.PUTSTATIC");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.PUTSTATIC passed");
    }
}
