import support.*;
public class Test {
    public static void main(String[] args) {
        ClassBuilder cb = ClassBuilder.of("BadMethodType");
        cb.cp().methodType("Ljava/lang/String;"); // field descriptor instead of method descriptor
        try {
            new MemoryLoader().define("BadMethodType", cb.build());
            throw new AssertionError("MethodType with field descriptor accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.9 passed");
    }
}
