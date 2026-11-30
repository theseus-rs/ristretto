import support.*;
public class Test {
    public interface I { static void s() {} }
    public static class Impl implements I {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("IfaceStatic").withMethod(9, "run", "(LTest$I;)V", 1, 1,
            c -> c.aload(0).invokeinterface("Test$I", "s", "()V", 1).returnVoid()).build();
        try {
            new MemoryLoader().define("IfaceStatic", bytes).getMethod("run", I.class).invoke(null, new Impl());
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (java.lang.reflect.InvocationTargetException e) {
            if (!(e.getCause() instanceof IncompatibleClassChangeError)) throw e.getCause();
        }
        System.out.println("JVMS.6.5.INVOKEINTERFACE.LINKING-110 passed");
    }
}
