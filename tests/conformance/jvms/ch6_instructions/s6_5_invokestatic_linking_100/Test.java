import support.*;
public class Test {
    public static class Host {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("StaticMissing").withMethod(9, "run", "()V", 1, 0,
            c -> c.invokestatic("Test$Host", "absent", "()V").returnVoid()).build();
        try {
            new MemoryLoader().define("StaticMissing", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoSuchMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKESTATIC.LINKING-100 passed");
    }
}
