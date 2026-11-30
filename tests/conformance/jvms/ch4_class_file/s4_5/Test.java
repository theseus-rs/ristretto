import support.*;
public class Test {
    public static void main(String[] args) {
        // Same name, different descriptors -> allowed
        byte[] ok = ClassBuilder.of("DiffDescFields")
            .withField(ClassBuilder.ACC_PUBLIC, "x", "I")
            .withField(ClassBuilder.ACC_PUBLIC, "x", "J").build();
        Class<?> cls = new MemoryLoader().define("DiffDescFields", ok);
        if (cls.getDeclaredFields().length != 2) throw new AssertionError("distinct descriptors allowed");
        // Same name, same descriptor -> rejected
        byte[] dup = ClassBuilder.of("DupFields")
            .withField(ClassBuilder.ACC_PUBLIC, "x", "I")
            .withField(ClassBuilder.ACC_PUBLIC, "x", "I").build();
        try {
            new MemoryLoader().define("DupFields", dup);
            throw new AssertionError("duplicate field accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.5 passed");
    }
}
