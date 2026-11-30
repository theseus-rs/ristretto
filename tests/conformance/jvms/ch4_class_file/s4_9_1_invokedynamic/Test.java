import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("BadIndyBytes");
        int mh = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic,
            cb.cp().methodRef("java/lang/Object", "toString", "()Ljava/lang/String;"));
        int bsm = cb.addBootstrapMethod(mh);
        int indy = cb.cp().invokeDynamic(bsm, "m", "()V");
        cb.withMethod(9, "bad", "()V", 1, 0, c -> c.u1(0xBA).u2(indy).u1(0).u1(1).returnVoid());
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("BadIndyBytes", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected ClassFormatError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.INVOKEDYNAMIC passed");
    }
}
