import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_arraylength");
        okCb.withMethod(9, "ok", "()I", 1, 0, c -> { c.iconst(4).newarray(10).arraylength().ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_arraylength", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==4)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_arraylength");
        badCb.withMethod(9, "bad", "()I", 1, 0, c -> { c.ldcString("notArr").arraylength().ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_arraylength", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.ARRAYLENGTH");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.ARRAYLENGTH passed");
    }
}
