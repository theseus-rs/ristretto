import support.*;
public class Test {
    public interface SampleInterface { int ping(); }
    public static class SampleImpl implements SampleInterface {
        public int ping() { return 1; }
        public String toString() { return "sample-impl"; }
    }
    public static void main(String[] args) throws Throwable {
        int flags = ClassBuilder.ACC_PUBLIC | ClassBuilder.ACC_STATIC;
        byte[] bytes = ClassBuilder.of("InterfaceObjectCaller")
            .withMethod(flags, "callToString", "(LTest$SampleInterface;)Ljava/lang/String;", 1, 1,
                c -> c.aload(0).invokeinterface("Test$SampleInterface", "toString", "()Ljava/lang/String;", 1).areturn())
            .withMethod(flags, "callClone", "(LTest$SampleInterface;)Ljava/lang/Object;", 1, 1,
                c -> c.aload(0).invokeinterface("Test$SampleInterface", "clone", "()Ljava/lang/Object;", 1).areturn())
            .build();
        Class<?> cls = new MemoryLoader().define("InterfaceObjectCaller", bytes);
        String res = (String) cls.getMethod("callToString", SampleInterface.class).invoke(null, new SampleImpl());
        if (!"sample-impl".equals(res)) throw new AssertionError("toString: " + res);
        try {
            cls.getMethod("callClone", SampleInterface.class).invoke(null, new SampleImpl());
            throw new AssertionError("protected clone resolved via interface");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.5.4.3.4.OBJECT passed");
    }
}
