import support.*;
public class Test {
    public static abstract class Base { public abstract void m(); }
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("SpecAbstractSub").superClass("Test$Base")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("Test$Base", "<init>", "()V").returnVoid())
            .withMethod(ClassBuilder.ACC_PUBLIC, "m", "()V", 1, 1,
                c -> c.aload(0).invokespecial("Test$Base", "m", "()V").returnVoid())
            .build();
        Base b = (Base) new MemoryLoader().define("SpecAbstractSub", bytes).getConstructor().newInstance();
        try {
            b.m();
            throw new AssertionError("expected AbstractMethodError");
        } catch (AbstractMethodError expected) {}
        System.out.println("JVMS.6.5.INVOKESPECIAL.RUNTIME-200 passed");
    }
}
