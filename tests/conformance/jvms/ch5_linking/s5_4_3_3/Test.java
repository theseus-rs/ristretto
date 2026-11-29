import support.*;
public class Test {
    public interface SampleIface { int ping(); }
    public static class SampleImpl implements SampleIface { public int ping() { return 1; } }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ClassRefToIface")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "call", "(LTest$SampleIface;)I", 1, 1,
                c -> c.aload(0).invokevirtual("Test$SampleIface", "ping", "()I").ireturn())
            .build();
        Class<?> cls = new MemoryLoader().define("ClassRefToIface", bytes);
        try {
            cls.getMethod("call", SampleIface.class).invoke(null, new SampleImpl());
            throw new AssertionError("class methodref to interface succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.3 passed");
    }
}
