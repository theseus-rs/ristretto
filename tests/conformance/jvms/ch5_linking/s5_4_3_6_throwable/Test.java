import java.lang.invoke.*;
import support.*;
public class Test {
    static class CustomError extends Error {}
    public static CallSite throwException(MethodHandles.Lookup l, String name, MethodType type) {
        throw new IllegalArgumentException("checked-or-runtime");
    }
    public static CallSite throwError(MethodHandles.Lookup l, String name, MethodType type) {
        throw new CustomError();
    }
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        ClassBuilder cb = ClassBuilder.of("BsmThrowables");
        String desc = "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;";
        int mhEx = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "throwException", desc));
        int mhErr = cb.cp().methodHandle(ClassBuilder.REF_invokeStatic, cb.cp().methodRef("Test", "throwError", desc));
        int indyEx = cb.cp().invokeDynamic(cb.addBootstrapMethod(mhEx), "ex", "()V");
        int indyErr = cb.cp().invokeDynamic(cb.addBootstrapMethod(mhErr), "err", "()V");
        cb.withMethod(flags, "runEx", "()V", 1, 0, c -> c.invokedynamic(indyEx).returnVoid())
          .withMethod(flags, "runErr", "()V", 1, 0, c -> c.invokedynamic(indyErr).returnVoid());
        Class<?> cls = new MemoryLoader().define("BsmThrowables", cb.build());
        try {
            cls.getMethod("runEx").invoke(null);
            throw new AssertionError("expected BootstrapMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof BootstrapMethodError)
                    || !(e.getCause().getCause() instanceof IllegalArgumentException)) throw e.getCause();
        }
        try {
            cls.getMethod("runErr").invoke(null);
            throw new AssertionError("expected CustomError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (Checks.javaMajorVersion() <= 8) {
                if (!(cause instanceof BootstrapMethodError) || !(cause.getCause() instanceof CustomError)) {
                    throw cause;
                }
            } else if (!(cause instanceof CustomError)) {
                throw cause;
            }
        }
        System.out.println("JVMS.5.4.3.6.THROWABLE passed");
    }
}
