import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_iaload");
        okCb.withMethod(9, "ok", "([I)I", 4, 1, c -> { c.aload(0).iconst(0); c.iconst(9); c.iastore().aload(0).iconst(0).iaload().ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_iaload", okCb.build());
        Object res = okCls.getMethod("ok", int[].class).invoke(null, new int[1]);
        if (!(((Integer)res)==9)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_iaload");
        badCb.withMethod(9, "bad", "()I", 3, 0, c -> { c.iconst(1).iconst(0).iaload().ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_iaload", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.IALOAD");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.IALOAD passed");
    }
}
