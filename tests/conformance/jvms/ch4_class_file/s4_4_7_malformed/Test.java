import support.*;
public class Test {
    public static void main(String[] args) {
        // Raw 0x00 byte in CONSTANT_Utf8
        ClassBuilder cb1 = ClassBuilder.of("RawNulUtf8");
        cb1.cp().utf8Raw(new byte[]{0x41, 0x00, 0x42});
        try {
            new MemoryLoader().define("RawNulUtf8", cb1.build());
            throw new AssertionError("raw NUL in CONSTANT_Utf8 accepted");
        } catch (ClassFormatError expected) {}
        // 4-byte standard UTF-8 sequence (F0 9F 98 80) in CONSTANT_Utf8
        ClassBuilder cb2 = ClassBuilder.of("FourByteUtf8");
        cb2.cp().utf8Raw(new byte[]{(byte)0xF0, (byte)0x9F, (byte)0x98, (byte)0x80});
        try {
            new MemoryLoader().define("FourByteUtf8", cb2.build());
            throw new AssertionError("4-byte UTF-8 in CONSTANT_Utf8 accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.4.7.MALFORMED passed");
    }
}
