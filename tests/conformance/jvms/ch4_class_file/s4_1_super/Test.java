import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("ZeroSuper").superClass(null).withDefaultConstructor().build();
        try {
            Class<?> cls = new MemoryLoader().define("ZeroSuper", bytes);
            throw new AssertionError("expected ClassFormatError");
        } catch (ClassFormatError expected) {
        }
        System.out.println("JVMS.4.1.SUPER passed");
    }
}
