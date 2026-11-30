import support.*;
public class Test {
    public static class Host { public static int s = 5; }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("GfStatic").withMethod(9, "run", "(LTest$Host;)I", 1, 1,
            c -> c.aload(0).getfield("Test$Host", "s", "I").ireturn()).build();
        try {
            new MemoryLoader().define("GfStatic", bytes).getMethod("run", Host.class).invoke(null, new Host());
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.GETFIELD.LINKING-110 passed");
    }
}
