import support.*;
public class Test {
    public static void main(String[] args) {
        // Unrecognized constant pool tag (e.g. tag 2)
        ClassBuilder cb1 = ClassBuilder.of("BadCpTag");
        cb1.cp().addRaw(new byte[]{2, 0, 0}, false);
        try {
            new MemoryLoader().define("BadCpTag", cb1.build());
            throw new AssertionError("unknown CP tag 2 accepted");
        } catch (ClassFormatError expected) {}
        // Out-of-range super_class index
        ClassBuilder cb2 = ClassBuilder.of("BadCpIndex").superClassIndex(999);
        try {
            new MemoryLoader().define("BadCpIndex", cb2.build());
            throw new AssertionError("out-of-range CP index accepted");
        } catch (ClassFormatError expected) {}
        // Unusable second slot of CONSTANT_Long
        ClassBuilder cb3 = ClassBuilder.of("BadWideSlot");
        int longIdx = cb3.cp().longVal(42L);
        cb3.withField(ClassBuilder.ACC_PUBLIC, "f", "I");
        // Point interface index to longIdx + 1 (unusable slot)
        cb3.addInterfaceIndex(longIdx + 1);
        try {
            new MemoryLoader().define("BadWideSlot", cb3.build());
            throw new AssertionError("unusable wide slot accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4 passed");
    }
}
