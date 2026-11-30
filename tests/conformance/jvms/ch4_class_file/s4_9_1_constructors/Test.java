import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // invokevirtual calling <init> -> VerifyError/ClassFormatError
        byte[] b1 = ClassBuilder.of("VirtInit").withMethod(9, "bad", "(Ljava/lang/Object;)V", 1, 1,
            c -> c.aload(0).invokevirtual("java/lang/Object", "<init>", "()V").returnVoid()).build();
        try {
            Class<?> c1 = new MemoryLoader().define("VirtInit", b1);
            c1.getMethod("bad", Object.class).invoke(null, new Object());
            throw new AssertionError("invokevirtual <init> accepted");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        // invokestatic calling <clinit> -> VerifyError/ClassFormatError
        byte[] b2 = ClassBuilder.of("StaticClinit").withMethod(9, "bad", "()V", 1, 0,
            c -> c.invokestatic("java/lang/Object", "<clinit>", "()V").returnVoid()).build();
        try {
            Class<?> c2 = new MemoryLoader().define("StaticClinit", b2);
            c2.getMethod("bad").invoke(null);
            throw new AssertionError("invokestatic <clinit> accepted");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e.getCause();
        }
        System.out.println("JVMS.4.9.1.CONSTRUCTORS passed");
    }
}
