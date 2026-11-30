import support.*;
public class Test {
    public interface I { void m(); }
    public static void main(String[] args) throws Throwable {
        byte[] implBytes = ClassBuilder.of("PkgImpl").addInterface("Test$I").withDefaultConstructor()
            .withMethod(0, "m", "()V", 1, 1, c -> c.returnVoid()).build();
        I obj = (I) new MemoryLoader().define("PkgImpl", implBytes).getConstructor().newInstance();
        try {
            obj.m();
            throw new AssertionError("expected IllegalAccessError");
        } catch (IllegalAccessError expected) {}
        System.out.println("JVMS.6.5.INVOKEINTERFACE.RUNTIME-200 passed");
    }
}
