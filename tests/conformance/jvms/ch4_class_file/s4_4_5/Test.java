import support.*;
public class Test {
    public static void main(String[] args) throws Exception {
        ClassBuilder cb = ClassBuilder.of("LongDoublePool");
        int lIdx = cb.cp().longVal(0x0102030405060708L);
        int dIdx = cb.cp().doubleVal(Double.longBitsToDouble(0x400921FB54442D18L));
        if (dIdx != lIdx + 2) throw new AssertionError("long must occupy 2 slots");
        cb.withMethod(9, "getL", "()J", 2, 0, c -> c.ldc2w(lIdx).lreturn());
        cb.withMethod(9, "getD", "()D", 2, 0, c -> c.ldc2w(dIdx).dreturn());
        Class<?> cls = new MemoryLoader().define("LongDoublePool", cb.build());
        if ((Long) cls.getMethod("getL").invoke(null) != 0x0102030405060708L) throw new AssertionError("long bits");
        if (Double.doubleToRawLongBits((Double) cls.getMethod("getD").invoke(null)) != 0x400921FB54442D18L) throw new AssertionError("double bits");
        // Referencing second slot lIdx+1 via ldc must fail
        ClassBuilder bad = ClassBuilder.of("BadLongSlot");
        int l2 = bad.cp().longVal(1L);
        bad.withMethod(9, "bad", "()I", 2, 0, c -> c.ldc(l2 + 1).ireturn());
        try {
            Class<?> bc = new MemoryLoader().define("BadLongSlot", bad.build());
            bc.getMethod("bad").invoke(null);
            throw new AssertionError("second slot of long referenced");
        } catch (ClassFormatError | VerifyError expected) {
        } catch (Exception e) {
            if (!(e.getCause() instanceof ClassFormatError || e.getCause() instanceof VerifyError)) throw e;
        }
        System.out.println("JVMS.4.4.5 passed");
    }
}
