import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("MultiMissing").withMethod(9, "run", "()Ljava/lang/Object;", 2, 0,
            c -> c.iconst(1).iconst(1).multianewarray("[[LNoSuchMultiElem;", 2).areturn()).build();
        try {
            new MemoryLoader().define("MultiMissing", bytes).getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.MULTIANEWARRAY.LINKING-100 passed");
    }
}
