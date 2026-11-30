import support.*;
public class Test {
    public static class Host {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("PsMissing").withMethod(9, "run", "()V", 1, 0,
            c -> c.iconst(1).putstatic("Test$Host", "missing", "I").returnVoid()).build();
        try {
            new MemoryLoader().define("PsMissing", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoSuchFieldError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchFieldError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.PUTSTATIC.LINKING-100 passed");
    }
}
