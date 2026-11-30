import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_new");
        okCb.withMethod(9, "ok", "()Ljava/lang/Object;", 2, 0, c -> { c.newObject("java/lang/Object").dup().invokespecial("java/lang/Object", "<init>", "()V").areturn(); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_new", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(res != null)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_new");
        badCb.withMethod(9, "bad", "()Ljava/lang/Object;", 1, 0, c -> { c.newObject("java/lang/Object").areturn(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_new", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.NEW");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.NEW passed");
    }
}
