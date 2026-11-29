import support.*;
public class Test {
    public static class OrdinaryClass {}
    public static void main(String[] args) {
        byte[] bytes = ClassBuilder.of("ImplementsClass").addInterface("Test$OrdinaryClass").build();
        try {
            new MemoryLoader().define("ImplementsClass", bytes);
            throw new AssertionError("non-interface superinterface succeeded");
        } catch (IncompatibleClassChangeError expected) {}
        System.out.println("JVMS.5.3.5.INTERFACE_KIND passed");
    }
}
