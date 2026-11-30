import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Recursive jsr in v49 bytecode -> VerifyError
        ClassBuilder cb = ClassBuilder.of("RecursiveJsr").majorVersion(49);
        cb.withMethod(9, "bad", "()V", 2, 1, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.jsr(sub).returnVoid().label(sub).astore(0).jsr(sub).ret(0);
        });
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("RecursiveJsr", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.2.SUBROUTINE passed");
    }
}
