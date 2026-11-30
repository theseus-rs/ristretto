import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("BigEndianPool");
        int idx = cb.cp().integer(0x12345678);
        cb.withMethod(9, "val", "()I", 1, 0, c -> c.ldc(idx).ireturn());
        byte[] bytes = cb.build();
        // Verify magic bytes are big-endian CA FE BA BE and decoded int matches 0x12345678.
        if ((bytes[0] & 0xFF) != 0xCA || (bytes[1] & 0xFF) != 0xFE
                || (bytes[2] & 0xFF) != 0xBA || (bytes[3] & 0xFF) != 0xBE) {
            throw new AssertionError("magic endianness");
        }
        Class<?> cls = new MemoryLoader().define("BigEndianPool", bytes);
        if ((Integer) cls.getMethod("val").invoke(null) != 0x12345678) throw new AssertionError("u4 decode");
        System.out.println("JVMS.2.1 passed");
    }
}
