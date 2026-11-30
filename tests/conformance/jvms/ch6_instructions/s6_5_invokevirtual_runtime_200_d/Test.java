import support.*;
public class Test {
    public interface A { default int m() { return 1; } }
    public interface B extends A { int m(); }
    public static abstract class Base implements B {}
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("VirtNoConcrete").superClass("Test$Base")
            .withMethod(ClassBuilder.ACC_PUBLIC, "<init>", "()V", 1, 1,
                c -> c.aload(0).invokespecial("Test$Base", "<init>", "()V").returnVoid())
            .build();
        Base obj = (Base) new MemoryLoader().define("VirtNoConcrete", bytes).getConstructor().newInstance();
        try {
            obj.m();
            throw new AssertionError("expected AbstractMethodError");
        } catch (AbstractMethodError expected) {}
        System.out.println("JVMS.6.5.INVOKEVIRTUAL.RUNTIME-200-D passed");
    }
}
