import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("IntFloatPool");
        int iIdx = cb.cp().integer(0x76543210);
        int fIdx = cb.cp().floatVal(Float.intBitsToFloat(0x3F800001));
        if (fIdx != iIdx + 1) throw new AssertionError("int constant must occupy 1 slot");
        cb.withMethod(9, "getI", "()I", 1, 0, c -> c.ldc(iIdx).ireturn());
        cb.withMethod(9, "getF", "()F", 1, 0, c -> c.ldc(fIdx).freturn());
        Class<?> cls = new MemoryLoader().define("IntFloatPool", cb.build());
        if ((Integer) cls.getMethod("getI").invoke(null) != 0x76543210) throw new AssertionError("int bits");
        if (Float.floatToRawIntBits((Float) cls.getMethod("getF").invoke(null)) != 0x3F800001) throw new AssertionError("float bits");
        System.out.println("JVMS.4.4.4 passed");
    }
}
