import support.*;
public class Test {
    public static class Host { public int inst = 1; }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("PsInst").withMethod(9, "run", "()V", 1, 0,
            c -> c.iconst(2).putstatic("Test$Host", "inst", "I").returnVoid()).build();
        try {
            new MemoryLoader().define("PsInst", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.PUTSTATIC.LINKING-110 passed");
    }
}
