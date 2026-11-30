import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // invokeinterface with wrong count (3 instead of 1) and/or non-zero 4th byte
        ClassBuilder cb = ClassBuilder.of("BadInvokeIface");
        int imr = cb.cp().interfaceMethodRef("java/lang/Runnable", "run", "()V");
        cb.withMethod(9, "bad", "(Ljava/lang/Runnable;)V", 1, 1,
            c -> c.aload(0).u1(0xB9).u2(imr).u1(1).u1(1).returnVoid());
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("BadInvokeIface", bytes);
            cls.getDeclaredMethods();
            cls.getMethod("bad").invoke(null);
            throw new AssertionError("expected ClassFormatError");
        } catch (VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.INVOKEINTERFACE passed");
    }
}
