import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        ClassBuilder cb = ClassBuilder.of("MissingBsm");
        cb.cp().invokeDynamic(0, "call", "()V");
        byte[] bytes = cb.build();
        try {
            Class<?> cls = new MemoryLoader().define("MissingBsm", bytes);
            throw new AssertionError("expected ClassFormatError");
        } catch (ClassFormatError expected) {
        }
        System.out.println("JVMS.4.7.23.REQUIRED passed");
    }
}
