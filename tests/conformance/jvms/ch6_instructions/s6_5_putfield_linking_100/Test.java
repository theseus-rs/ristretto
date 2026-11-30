import support.*;
public class Test {
    public static class Host {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("PfMissing").withMethod(9, "run", "(LTest$Host;)V", 2, 1,
            c -> c.aload(0).iconst(1).putfield("Test$Host", "missing", "I").returnVoid()).build();
        try {
            new MemoryLoader().define("PfMissing", bytes).getMethod("run", Host.class).invoke(null, new Host());
            throw new AssertionError("expected NoSuchFieldError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchFieldError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.PUTFIELD.LINKING-100 passed");
    }
}
