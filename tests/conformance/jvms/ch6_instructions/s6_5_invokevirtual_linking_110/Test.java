import support.*;
public class Test {
    public static class Host { public static void s() {} }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("VirtStatic").withMethod(9, "run", "(LTest$Host;)V", 1, 1,
            c -> c.aload(0).invokevirtual("Test$Host", "s", "()V").returnVoid()).build();
        try {
            new MemoryLoader().define("VirtStatic", bytes).getMethod("run", Host.class).invoke(null, new Host());
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.LINKING-110 passed");
    }
}
