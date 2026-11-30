import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("JsrInV52").majorVersion(52);
        cb.withMethod(9, "bad", "()V", 1, 1, c -> {
            CodeBuilder.Label sub = c.newLabel();
            c.jsr(sub).returnVoid().label(sub).astore(0).ret(0);
        });
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("JsrInV52", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected VerifyError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.LEGACY passed");
    }
}
