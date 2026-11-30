import support.*;
public class Test {
    public static class Host {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("GsMissing").withMethod(9, "run", "()I", 1, 0,
            c -> c.getstatic("Test$Host", "missing", "I").ireturn()).build();
        try {
            new MemoryLoader().define("GsMissing", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoSuchFieldError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchFieldError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.GETSTATIC.LINKING-100 passed");
    }
}
