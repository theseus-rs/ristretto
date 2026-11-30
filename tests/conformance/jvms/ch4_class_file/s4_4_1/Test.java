import support.*;
public class Test {
    public static void main(String[] args) {
        // CONSTANT_Class whose name_index points to CONSTANT_Integer instead of CONSTANT_Utf8
        ClassBuilder cb = ClassBuilder.of("BadClassConst");
        int intIdx = cb.cp().integer(7);
        int badClassIdx = cb.cp().addRaw(new byte[]{ClassBuilder.TAG_CLASS, (byte)(intIdx >>> 8), (byte)intIdx}, false);
        cb.addInterfaceIndex(badClassIdx);
        try {
            new MemoryLoader().define("BadClassConst", cb.build());
            throw new AssertionError("CONSTANT_Class pointing to Integer accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.1 passed");
    }
}
