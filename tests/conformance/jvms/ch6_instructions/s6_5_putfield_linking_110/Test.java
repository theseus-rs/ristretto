import support.*;
public class Test {
    public static class Host { public static int s = 1; }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("PfStatic").withMethod(9, "run", "(LTest$Host;)V", 2, 1,
            c -> c.aload(0).iconst(2).putfield("Test$Host", "s", "I").returnVoid()).build();
        try {
            new MemoryLoader().define("PfStatic", bytes).getMethod("run", Host.class).invoke(null, new Host());
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.PUTFIELD.LINKING-110 passed");
    }
}
