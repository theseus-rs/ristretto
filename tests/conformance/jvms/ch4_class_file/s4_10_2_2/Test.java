import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Legacy v49 paths with different stack heights merging -> VerifyError
        ClassBuilder cb = ClassBuilder.of("LegacyHeightMismatch").majorVersion(49);
        cb.withMethod(9, "bad", "(I)I", 3, 1, c -> {
            CodeBuilder.Label join = c.newLabel();
            c.iload(0).ifeq(join).iconst(1).label(join).iconst(2).ireturn();
        });
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("LegacyHeightMismatch", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.2.2 passed");
    }
}
