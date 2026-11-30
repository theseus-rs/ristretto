import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] badField = ClassBuilder.of("BadFieldName").withField(ClassBuilder.ACC_PUBLIC, "a;b", "I").build();
        try {
            new MemoryLoader().define("BadFieldName", badField);
            throw new AssertionError("forbidden field separator accepted");
        } catch (ClassFormatError expected) {}
        byte[] badMethod = ClassBuilder.of("BadMethodName")
            .withMethod(9, "foo<bar>", "()V", 0, 0, c -> c.returnVoid()).build();
        try {
            new MemoryLoader().define("BadMethodName", badMethod);
            throw new AssertionError("angle bracket in method name accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.2.2 passed");
    }
}
