import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("VhMissingType").withMethod(9, "run", "()V", 1, 0,
            c -> c.aconstNull().invokevirtual("java/lang/invoke/VarHandle", "get", "()LMissingVhType;").pop().returnVoid()).build();
        try {
            new MemoryLoader().define("VhMissingType", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.LINKING-130 passed");
    }
}
