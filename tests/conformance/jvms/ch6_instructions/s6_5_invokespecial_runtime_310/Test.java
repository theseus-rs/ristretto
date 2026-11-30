import support.*;
public class Test {
    public interface I { void m(); }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("SubSpecIfaceAbs").addInterface("Test$I").withDefaultConstructor()
            .withMethod(ClassBuilder.ACC_PUBLIC, "m", "()V", 1, 1,
                c -> c.aload(0).invokespecialInterface("Test$I", "m", "()V").returnVoid())
            .build();
        I obj = (I) new MemoryLoader().define("SubSpecIfaceAbs", bytes).getConstructor().newInstance();
        try {
            obj.m();
            throw new AssertionError("expected AbstractMethodError");
        } catch (AbstractMethodError expected) {}
        System.out.println("JVMS.6.5.INVOKESPECIAL.RUNTIME-310 passed");
    }
}
