import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // v52 class with branch target missing required StackMapTable -> VerifyError
        ClassBuilder cb = ClassBuilder.of("MissingSmtV52").majorVersion(52);
        cb.withMethod(9, "bad", "(I)I", 1, 1, c -> {
            CodeBuilder.Label t = c.newLabel();
            c.iload(0).ifeq(t).iconst(1).ireturn().label(t).iconst(2).ireturn();
        });
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("MissingSmtV52", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.10.1 passed");
    }
}
