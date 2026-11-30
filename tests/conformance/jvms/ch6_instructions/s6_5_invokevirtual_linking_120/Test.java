import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("MhMissingParam").withMethod(9, "run", "()V", 2, 0,
            c -> c.aconstNull().aconstNull().invokevirtual("java/lang/invoke/MethodHandle", "invokeExact", "(LMissingMhParam;)V").returnVoid()).build();
        try {
            new MemoryLoader().define("MhMissingParam", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.LINKING-120 passed");
    }
}
