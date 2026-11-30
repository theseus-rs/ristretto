import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("CheckcastMissing").withMethod(9, "run", "(Ljava/lang/Object;)Ljava/lang/Object;", 1, 1,
            c -> c.aload(0).checkcast("NoSuchCastTarget").areturn()).build();
        Class<?> cls = new MemoryLoader().define("CheckcastMissing", bytes);
        try {
            cls.getMethod("run", Object.class).invoke(null, "non-null");
            throw new AssertionError("expected NoClassDefFoundError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoClassDefFoundError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.CHECKCAST.LINKING-100 passed");
    }
}
