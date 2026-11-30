import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Reading unset local 0 -> VerifyError
        byte[] unset = ClassBuilder.of("UnsetLocal")
            .withMethod(9, "bad", "()I", 1, 1, c -> c.iload(0).ireturn()).build();
        try {
            new MemoryLoader().define("UnsetLocal", unset).getMethod("bad").invoke(null);
            throw new AssertionError("reading unset local accepted");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        // Valid store establishes new type in local 0 (overwriting reference with int)
        byte[] ok = ClassBuilder.of("RestoreLocal")
            .withMethod(9, "ok", "(Ljava/lang/String;)I", 1, 1, c -> c.bipush(7).istore(0).iload(0).ireturn()).build();
        if ((Integer) new MemoryLoader().define("RestoreLocal", ok).getMethod("ok", String.class).invoke(null, "hi") != 7) {
            throw new AssertionError();
        }
        System.out.println("JVMS.4.10.1.7 passed");
    }
}
