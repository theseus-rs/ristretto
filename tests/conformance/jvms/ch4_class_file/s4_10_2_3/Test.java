import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("LegacyWideOverwrite").majorVersion(49);
        cb.withMethod(9, "bad", "()J", 2, 2, c -> c.lconst(1L).lstore(0).iconst(2).istore(1).lload(0).lreturn());
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("LegacyWideOverwrite", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.2.3 passed");
    }
}
