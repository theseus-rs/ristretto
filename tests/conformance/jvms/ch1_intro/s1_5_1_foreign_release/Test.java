import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("Preview68").version(68, 65535).withDefaultConstructor().build();
        try {
            new MemoryLoader().define("Preview68", bytes);
            throw new AssertionError("68.65535 loaded on Java 25");
        } catch (UnsupportedClassVersionError expected) {}
        System.out.println("JVMS.1.5.1.FOREIGN_RELEASE passed");
    }
}
