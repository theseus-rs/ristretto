import support.*;
public class Test {
    public static class Host { public static final int F = 1; }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("PsFinal").withMethod(9, "run", "()V", 1, 0,
            c -> c.iconst(2).putstatic("Test$Host", "F", "I").returnVoid()).build();
        try {
            new MemoryLoader().define("PsFinal", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected IllegalAccessError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.PUTSTATIC.LINKING-120 passed");
    }
}
