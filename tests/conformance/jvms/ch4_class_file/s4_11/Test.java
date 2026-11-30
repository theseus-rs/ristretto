import support.*;
public class Test {
    public static void main(String[] args) {
        StringBuilder sb255 = new StringBuilder();
        for (int i = 0; i < 255; i++) sb255.append('[');
        sb255.append('I');
        byte[] ok = ClassBuilder.of("Arr255").withField(ClassBuilder.ACC_PUBLIC, "a", sb255.toString()).build();
        new MemoryLoader().define("Arr255", ok);
        byte[] bad = ClassBuilder.of("Arr256").withField(ClassBuilder.ACC_PUBLIC, "a", "[" + sb255.toString()).build();
        try {
            new MemoryLoader().define("Arr256", bad);
            throw new AssertionError("256-dim array descriptor accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.11 passed");
    }
}
