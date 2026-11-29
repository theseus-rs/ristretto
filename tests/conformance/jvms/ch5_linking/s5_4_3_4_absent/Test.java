import support.*;
public class Test {
    public interface SampleInterface { int ping(); }
    public static class SampleImpl implements SampleInterface { public int ping() { return 1; } }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("AbsentInterfaceCaller")
            .withMethod(ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC, "callAbsent", "(LTest$SampleInterface;)V", 1, 1,
                c -> c.aload(0).invokeinterface("Test$SampleInterface", "noSuchInterfaceMethod", "()V", 1).returnVoid())
            .build();
        Class<?> cls = new MemoryLoader().define("AbsentInterfaceCaller", bytes);
        try {
            cls.getMethod("callAbsent", SampleInterface.class).invoke(null, new SampleImpl());
            throw new AssertionError("absent interface method succeeded");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.4.ABSENT passed");
    }
}
