import support.*;
public class Test {
    public interface A { default int m() { return 1; } }
    public interface B extends A { int m(); }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("AbstractOverride").addInterface("Test$B").withDefaultConstructor().build();
        A obj = (A) new MemoryLoader().define("AbstractOverride", bytes).getConstructor().newInstance();
        try {
            obj.m();
            throw new AssertionError("expected AbstractMethodError");
        } catch (AbstractMethodError expected) {}
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-310 passed");
    }
}
