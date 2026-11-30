import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] voidParam = ClassBuilder.of("VoidParam")
            .withMethod(9, "m", "(V)V", 0, 0, c -> c.returnVoid()).build();
        try {
            new MemoryLoader().define("VoidParam", voidParam);
            throw new AssertionError("(V)V accepted");
        } catch (ClassFormatError expected) {}
        byte[] trailing = ClassBuilder.of("TrailingDesc")
            .withMethod(9, "m", "()VI", 0, 0, c -> c.returnVoid()).build();
        try {
            new MemoryLoader().define("TrailingDesc", trailing);
            throw new AssertionError("()VI accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.3.3 passed");
    }
}
