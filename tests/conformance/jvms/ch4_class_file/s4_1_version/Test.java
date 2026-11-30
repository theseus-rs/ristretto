import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("FutureMajor").version(70, 0).withDefaultConstructor().build();
        try {
            Class<?> cls = new MemoryLoader().define("FutureMajor", bytes);
            throw new AssertionError("expected UnsupportedClassVersionError");
        } catch (UnsupportedClassVersionError expected) {
        }
        System.out.println("JVMS.4.1.VERSION passed");
    }
}
