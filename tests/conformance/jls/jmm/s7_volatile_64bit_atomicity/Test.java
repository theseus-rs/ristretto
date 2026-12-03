import support.Checks;

public class Test {
    static final long VAL_A = 0x1111222233334444L;
    static final long VAL_B = 0xAAAABBBBCCCCDDDDL;
    static final double DBL_A = Double.longBitsToDouble(0x3FF0000000000000L); // 1.0
    static final double DBL_B = Double.longBitsToDouble(0x4028000000000001L);

    static volatile long vLong = VAL_A;
    static volatile double vDouble = DBL_A;
    static volatile boolean stop = false;
    static volatile String error = null;

    public static void main(String[] args) throws Exception {
        Thread writer = new Thread(() -> {
            for (int i = 0; i < 20000; i++) {
                vLong = ((i & 1) == 0) ? VAL_A : VAL_B;
                vDouble = ((i & 1) == 0) ? DBL_A : DBL_B;
            }
            stop = true;
        });
        Thread reader = new Thread(() -> {
            while (!stop) {
                long l = vLong;
                if (l != VAL_A && l != VAL_B) {
                    error = "torn volatile long: " + Long.toHexString(l);
                    return;
                }
                double d = vDouble;
                long bits = Double.doubleToRawLongBits(d);
                if (bits != Double.doubleToRawLongBits(DBL_A) && bits != Double.doubleToRawLongBits(DBL_B)) {
                    error = "torn volatile double: " + Long.toHexString(bits);
                    return;
                }
            }
        });
        writer.start();
        reader.start();
        writer.join(10000);
        reader.join(10000);
        Checks.assertTrue(error == null, "64-bit volatile atomicity: " + error);
        System.out.println("JLS.17.7.VOLATILE_64BIT_ATOMICITY passed");
    }
}
