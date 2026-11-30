import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        // catch_type = 0 catches every Throwable
        ClassBuilder ok = ClassBuilder.of("CatchAllHandler").majorVersion(49);
        ok.withMethod(9, "run", "()I", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.label(s).newObject("java/lang/Error").dup().invokespecial("java/lang/Error", "<init>", "()V").athrow().label(e)
             .label(h).pop().bipush(7).ireturn()
             .tryCatch(s, e, h, null);
        });
        if ((Integer) new MemoryLoader().define("CatchAllHandler", ok.build()).getMethod("run").invoke(null) != 7) {
            throw new AssertionError("catch_type=0 failed");
        }
        // catch_type naming non-Throwable (java/lang/String) -> VerifyError
        ClassBuilder bad = ClassBuilder.of("NonThrowableCatch").majorVersion(49);
        bad.withMethod(9, "bad", "()V", 2, 0, c -> {
            CodeBuilder.Label s = c.newLabel(), e = c.newLabel(), h = c.newLabel();
            c.label(s).nop().label(e).returnVoid().label(h).pop().returnVoid()
             .tryCatch(s, e, h, "java/lang/String");
        });
        try {
            Class<?> cls = new MemoryLoader().define("NonThrowableCatch", bad.build());
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("non-Throwable catch_type accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException ite) {
            if (!(ite.getCause() instanceof VerifyError)) throw new AssertionError(ite.getCause());
        }
        System.out.println("JVMS.4.7.3.HANDLER passed");
    }
}
