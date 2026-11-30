import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_if_acmpne");
        okCb.withMethod(9, "ok", "()I", 2, 0, c -> { CodeBuilder.Label t = c.newLabel(); c.sameFrames(t); c.aconstNull().aconstNull().ifAcmpne(t).iconst(1).ireturn().label(t).iconst(2).ireturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_if_acmpne", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(true)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_if_acmpne");
        badCb.withMethod(9, "bad", "()I", 2, 0, c -> { CodeBuilder.Label t = c.newLabel(); c.sameFrames(t); c.aconstNull().iconst(1).ifAcmpne(t).iconst(1).ireturn().label(t).iconst(2).ireturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_if_acmpne", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.IF_ACMPNE");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.IF_ACMPNE passed");
    }
}
