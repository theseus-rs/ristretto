import java.lang.invoke.*;
import support.*;
public class Test {
    public static class FieldHost {}
    public static void main(String[] args) throws Throwable {
        if (foreign.Visible.anchor() != 7) throw new AssertionError();
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        ClassBuilder cb = ClassBuilder.of("MethodTypeLdc");
        int validMt = cb.cp().methodType("(LTest$FieldHost;I)Ljava/lang/String;");
        int missingMt = cb.cp().methodType("(LMissingMethodTypeParam;)V");
        int hiddenMt = cb.cp().methodType("()Lforeign/PackageHidden;");
        cb.withMethod(flags, "valid", "()Ljava/lang/invoke/MethodType;", 1, 0, c -> c.ldc(validMt).areturn())
          .withMethod(flags, "missing", "()Ljava/lang/invoke/MethodType;", 1, 0, c -> c.ldc(missingMt).areturn())
          .withMethod(flags, "hidden", "()Ljava/lang/invoke/MethodType;", 1, 0, c -> c.ldc(hiddenMt).areturn());
        Class<?> cls = new MemoryLoader().define("MethodTypeLdc", cb.build());
        MethodType actual = (MethodType) cls.getMethod("valid").invoke(null);
        if (!MethodType.methodType(String.class, FieldHost.class, int.class).equals(actual)) {
            throw new AssertionError("valid MethodType mismatch");
        }
        try {
            cls.getMethod("missing").invoke(null);
            throw new AssertionError("missing MethodType resolved");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        try {
            cls.getMethod("hidden").invoke(null);
            throw new AssertionError("hidden MethodType resolved");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.5.TYPE passed");
    }
}
