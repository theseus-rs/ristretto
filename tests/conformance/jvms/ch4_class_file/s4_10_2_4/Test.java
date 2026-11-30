import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("LegacyUninitUse").majorVersion(49);
        cb.withMethod(9, "bad", "()I", 2, 0, c -> c.newObject("java/lang/Object").invokevirtual("java/lang/Object", "hashCode", "()I").ireturn());
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("LegacyUninitUse", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.2.4 passed");
    }
}
