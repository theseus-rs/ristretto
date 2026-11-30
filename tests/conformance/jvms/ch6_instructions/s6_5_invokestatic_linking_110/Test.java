import support.*;
public class Test {
    public static class Host { public void inst() {} }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("StaticCallsInst").withMethod(9, "run", "()V", 1, 0,
            c -> c.invokestatic("Test$Host", "inst", "()V").returnVoid()).build();
        try {
            new MemoryLoader().define("StaticCallsInst", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKESTATIC.LINKING-110 passed");
    }
}
