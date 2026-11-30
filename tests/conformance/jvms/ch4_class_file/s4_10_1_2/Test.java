import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // null assignable to reference type -> passes
        byte[] ok = ClassBuilder.of("NullRefOk").withMethod(9, "ok", "()Ljava/lang/String;", 1, 0, c -> c.aconstNull().areturn()).build();
        if (new MemoryLoader().define("NullRefOk", ok).getMethod("ok").invoke(null) != null) throw new AssertionError();
        // null NOT assignable to int -> VerifyError
        byte[] bad = ClassBuilder.of("NullToIntBad").withMethod(9, "bad", "()I", 1, 0, c -> c.aconstNull().ireturn()).build();
        try {
            new MemoryLoader().define("NullToIntBad", bad).getMethod("bad").invoke(null);
            throw new AssertionError("null assigned to int");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1.2 passed");
    }
}
