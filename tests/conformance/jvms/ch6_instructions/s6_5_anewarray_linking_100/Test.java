import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("AnewMissing").withMethod(9, "run", "()Ljava/lang/Object;", 1, 0,
            c -> c.iconst(1).anewarray("NoSuchComponentType").areturn()).build();
        Class<?> cls = new MemoryLoader().define("AnewMissing", bytes);
        try {
            cls.getMethod("run").invoke(null);
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.ANEWARRAY.LINKING-100 passed");
    }
}
