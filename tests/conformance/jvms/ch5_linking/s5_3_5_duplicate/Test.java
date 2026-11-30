import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("DuplicateTarget").build();
        MemoryLoader loader = new MemoryLoader();
        if (loader.define("DuplicateTarget", bytes) == null) throw new AssertionError("first define null");
        try {
            loader.define("DuplicateTarget", bytes);
            throw new AssertionError("duplicate definition succeeded");
        } catch (LinkageError expected) {}
        System.out.println("JVMS.5.3.5.DUPLICATE passed");
    }
}
