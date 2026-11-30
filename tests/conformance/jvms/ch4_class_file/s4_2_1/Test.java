import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("pkg.DottedName").withDefaultConstructor().build();
        try {
            Class<?> cls = new MemoryLoader().define("pkg.DottedName", bytes);
            throw new AssertionError("expected ClassFormatError");
        } catch (ClassFormatError expected) {
        }
        System.out.println("JVMS.4.2.1 passed");
    }
}
