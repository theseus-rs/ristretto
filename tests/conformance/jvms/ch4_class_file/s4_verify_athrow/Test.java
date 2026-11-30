import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder okCb = ClassBuilder.of("Ok_s4_verify_athrow");
        okCb.withMethod(9, "ok", "()I", 2, 0, c -> { CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
c.label(s).newObject("java/lang/RuntimeException").dup().invokespecial("java/lang/RuntimeException", "<init>", "()V").athrow().label(e)
.label(h).pop().iconst(1).ireturn().tryCatch(s, e, h, "java/lang/RuntimeException");
java.io.ByteArrayOutputStream smt = new java.io.ByteArrayOutputStream();
ClassBuilder.writeU2(smt, 1); smt.write(64 + 8); smt.write(7); ClassBuilder.writeU2(smt, c.cp().classInfo("java/lang/RuntimeException"));
c.withCodeAttribute("StackMapTable", smt.toByteArray()); });
        Class<?> okCls = new MemoryLoader().define("Ok_s4_verify_athrow", okCb.build());
        Object res = okCls.getMethod("ok").invoke(null);
        if (!(((Integer)res)==1)) throw new AssertionError("valid verify exec failed: " + res);

        ClassBuilder badCb = ClassBuilder.of("Bad_s4_verify_athrow");
        badCb.withMethod(9, "bad", "()V", 1, 0, c -> { c.ldcString("notThrowable").athrow(); });
        try {
            Class<?> badCls = new MemoryLoader().define("Bad_s4_verify_athrow", badCb.build());
            badCls.getDeclaredMethods();
            badCls.getMethod("bad").invoke(null);
            throw new AssertionError("invalid bytecode passed verification for JVMS.4.VERIFY.ATHROW");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        } catch (IllegalArgumentException ignored) {
            // bad method had parameters; getDeclaredMethods alone triggers verify only if linked, so force via Class.forName below if needed
            throw new AssertionError("bad method should have ()V or matching args");
        }
        System.out.println("JVMS.4.VERIFY.ATHROW passed");
    }
}
