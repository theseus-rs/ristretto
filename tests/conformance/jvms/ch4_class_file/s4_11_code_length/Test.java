import support.*;
import java.io.ByteArrayOutputStream;
public class Test {
    public static void main(String[] args) throws Exception {
        // 65535-byte code_length (65534 nops + return) -> legal!
        byte[] maxCode = new byte[65535];
        maxCode[65534] = (byte) 0xB1;
        byte[] ok = ClassBuilder.of("MaxCode65535").withMethodRawCode(9, "ok", "()V", 0, 0, maxCode).build();
        new MemoryLoader().define("MaxCode65535", ok).getMethod("ok").invoke(null);
        // 65536-byte code_length -> ClassFormatError!
        byte[] tooBig = new byte[65536];
        tooBig[65535] = (byte) 0xB1;
        byte[] bad = ClassBuilder.of("Code65536").withMethodRawCode(9, "bad", "()V", 0, 0, tooBig).build();
        try {
            new MemoryLoader().define("Code65536", bad);
            throw new AssertionError("65536-byte code_length accepted");
        } catch (ClassFormatError expected) {}
        System.out.println("JVMS.4.11.CODE_LENGTH passed");
    }
}
