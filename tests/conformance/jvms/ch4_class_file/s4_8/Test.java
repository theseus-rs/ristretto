import support.*;
public class Test {
    public static void main(String[] args) {
        byte[] valid = ClassBuilder.of("TrimAndTrail").withDefaultConstructor().build();
        try {
            new MemoryLoader().define("TrimAndTrail", ClassBuilder.truncate(valid, valid.length - 3));
            throw new AssertionError("truncated classfile accepted");
        } catch (ClassFormatError expected) {}
        try {
            new MemoryLoader().define("TrimAndTrail", ClassBuilder.append(valid, (byte) 0x00));
            throw new AssertionError("trailing byte accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.8 passed");
    }
}
