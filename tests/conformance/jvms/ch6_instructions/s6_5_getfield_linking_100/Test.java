import support.*;
public class Test {
    public static class Host {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("GfMissing").withMethod(9, "run", "(LTest$Host;)I", 1, 1,
            c -> c.aload(0).getfield("Test$Host", "missing", "I").ireturn()).build();
        try {
            new MemoryLoader().define("GfMissing", bytes).getMethod("run", Host.class).invoke(null, new Host());
            throw new AssertionError("expected NoSuchFieldError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchFieldError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.GETFIELD.LINKING-100 passed");
    }
}
