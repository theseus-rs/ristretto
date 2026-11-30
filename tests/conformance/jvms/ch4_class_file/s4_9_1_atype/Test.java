import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("BadAtype")
            .withMethod(9, "bad", "()Ljava/lang/Object;", 1, 0, c -> c.iconst(1).newarray(99).areturn()).build();
        try {
            Class<?> cls = new MemoryLoader().define("BadAtype", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.ATYPE passed");
    }
}
