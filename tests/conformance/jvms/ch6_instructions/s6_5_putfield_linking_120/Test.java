import support.*;
public class Test {
    public static class Host { public final int f = 1; }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("PfFinal").withMethod(9, "run", "(LTest$Host;)V", 2, 1,
            c -> c.aload(0).iconst(2).putfield("Test$Host", "f", "I").returnVoid()).build();
        try {
            new MemoryLoader().define("PfFinal", bytes).getMethod("run", Host.class).invoke(null, new Host());
            throw new AssertionError("expected IllegalAccessError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IllegalAccessError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.PUTFIELD.LINKING-120 passed");
    }
}
