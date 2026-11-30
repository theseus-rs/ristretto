import support.*;
public class Test {
    public static class Host { public int inst = 5; }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("GsInst").withMethod(9, "run", "()I", 1, 0,
            c -> c.getstatic("Test$Host", "inst", "I").ireturn()).build();
        try {
            new MemoryLoader().define("GsInst", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.GETSTATIC.LINKING-110 passed");
    }
}
