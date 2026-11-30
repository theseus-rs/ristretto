import support.*;
public class Test {
    public static void main(String[] args) throws Throwable {
        byte[] bytes = ClassBuilder.of("BadMinor").version(69, 1).withDefaultConstructor().build();
        try {
            Class<?> cls = new MemoryLoader().define("BadMinor", bytes);
            throw new AssertionError("expected UnsupportedClassVersionError");
        } catch (UnsupportedClassVersionError expected) {
        }
        System.out.println("JVMS.4.1.MINOR passed");
    }
}
