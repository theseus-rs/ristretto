import support.*;
public class Test {
    public interface I {}
    public static class Impl implements I {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("IfaceMissing").withMethod(9, "run", "(LTest$I;)V", 1, 1,
            c -> c.aload(0).invokeinterface("Test$I", "absent", "()V", 1).returnVoid()).build();
        try {
            new MemoryLoader().define("IfaceMissing", bytes).getMethod("run", I.class).invoke(null, new Impl());
            throw new AssertionError("expected NoSuchMethodError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof NoSuchMethodError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEINTERFACE.LINKING-100 passed");
    }
}
