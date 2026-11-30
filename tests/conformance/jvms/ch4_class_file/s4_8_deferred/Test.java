import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        // Structurally valid class referencing a nonexistent method loads fine and fails only when called.
        byte[] bytes = ClassBuilder.of("DeferredMissing")
            .withMethod(9, "ok", "()I", 1, 0, c -> c.iconst(5).ireturn())
            .withMethod(9, "callMissing", "()V", 1, 0,
                c -> c.invokestatic("java/lang/Object", "definitelyNoSuchMethod", "()V").returnVoid()).build();
        Class<?> cls = new MemoryLoader().define("DeferredMissing", bytes);
        if ((Integer) cls.getMethod("ok").invoke(null) != 5) throw new AssertionError("ok failed");
        try {
            cls.getMethod("callMissing").invoke(null);
            throw new AssertionError("expected NoSuchMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.4.8.DEFERRED passed");
    }
}
