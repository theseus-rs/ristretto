import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ExitNullMon").withMethod(9, "run", "()V", 1, 0,
            c -> c.aconstNull().monitorexit().returnVoid()).build();
        try {
            new MemoryLoader().define("ExitNullMon", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NPE");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NullPointerException)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.MONITOREXIT.RUNTIME-100 passed");
    }
}
