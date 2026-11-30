import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("InstofMissing").withMethod(9, "run", "(Ljava/lang/Object;)I", 1, 1,
            c -> c.aload(0).instanceOf("NoSuchInstanceofTarget").ireturn()).build();
        try {
            new MemoryLoader().define("InstofMissing", bytes).getMethod("run", Object.class).invoke(null, "x");
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INSTANCEOF.LINKING-100 passed");
    }
}
