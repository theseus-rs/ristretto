import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_invokeinterface");
        okCb.withMethod(9, "ok", "()I", 1, 0, c -> { c.ldcString("abc").invokeinterface("java/lang/CharSequence", "length", "()I", 1).ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_invokeinterface", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==3)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_invokeinterface");
        badCb.withMethod(9, "bad", "()I", 1, 0, c -> { c.iconst(1).invokeinterface("java/lang/CharSequence", "length", "()I", 1).ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_invokeinterface", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.INVOKEINTERFACE");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.INVOKEINTERFACE passed");
    }
}
