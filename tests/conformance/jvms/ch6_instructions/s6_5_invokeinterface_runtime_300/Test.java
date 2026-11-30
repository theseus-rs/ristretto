import support.*;
public class Test {
    public interface A { default int m() { return 1; } }
    public interface B { default int m() { return 2; } }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ConflictIface").addInterface("Test$A").addInterface("Test$B").withDefaultConstructor().build();
        A obj = (A) new MemoryLoader().define("ConflictIface", bytes).getConstructor().newInstance();
        try {
            obj.m();
            throw new AssertionError("expected IncompatibleClassChangeError");
        } catch (IncompatibleClassChangeError expected) {}
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-300 passed");
    }
}
