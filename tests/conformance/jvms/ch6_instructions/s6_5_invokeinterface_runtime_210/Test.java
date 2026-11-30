import support.*;
public class Test {
    public interface I { void m(); }
    public static void main(String[] args) throws Throwable {
        byte[] implBytes = ClassBuilder.of("MissingImpl").addInterface("Test$I").withDefaultConstructor().build();
        I obj = (I) new MemoryLoader().define("MissingImpl", implBytes).getConstructor().newInstance();
        try {
            obj.m();
            throw new AssertionError("expected AbstractMethodError");
        } catch (AbstractMethodError expected) {}
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-210 passed");
    }
}
