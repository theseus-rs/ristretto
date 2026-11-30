import support.*;
public class Test {
    public static void main(String[] args) {
        // SourceFile attribute must have length 2; give it length 4 -> ClassFormatError
        byte[] bad = ClassBuilder.of("BadAttrLen").withAttribute("SourceFile", new byte[]{0, 1, 0, 0}).build();
        try {
            new MemoryLoader().define("BadAttrLen", bad);
            throw new AssertionError("inconsistent SourceFile length accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.7 passed");
    }
}
