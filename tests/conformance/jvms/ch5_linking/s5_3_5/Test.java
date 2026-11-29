import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("ActualInternalName").build();
        MemoryLoader loader = new MemoryLoader();
        try {
            loader.define("RequestedDifferentName", bytes);
            throw new AssertionError("wrong binary name succeeded");
        } catch (NoClassDefFoundError expected) {}
        System.out.println("JVMS.5.3.5 passed");
    }
}
