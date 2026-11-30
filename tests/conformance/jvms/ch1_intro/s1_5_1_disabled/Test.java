import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("Preview69").version(69, 65535).withDefaultConstructor().build();
        try {
            new MemoryLoader().define("Preview69", bytes);
            throw new AssertionError("69.65535 loaded with preview disabled");
        } catch (UnsupportedClassVersionError expected) {}
        System.out.println("JVMS.1.5.1.DISABLED passed");
    }
}
