import support.Checks;

public class Test {
    static int intDivEdge(int a, int b) { return a / b; }
    static int intRemEdge(int a, int b) { return a % b; }
    static long longDivEdge(long a, long b) { return a / b; }
    static long longRemEdge(long a, long b) { return a % b; }
    static int shiftMaskInt(int v, int s) { return ((v << s) ^ (v >> s) ^ (v >>> s)); }
    static long shiftMaskLong(long v, int s) { return ((v << s) ^ (v >> s) ^ (v >>> s)); }
    static int nanCmpFloat(float a, float b) {
        int r = 0;
        if (a < b) r |= 1;
        if (a <= b) r |= 2;
        if (a > b) r |= 4;
        if (a >= b) r |= 8;
        if (a == b) r |= 16;
        if (a != b) r |= 32;
        return r;
    }
    static int nanCmpDouble(double a, double b) {
        int r = 0;
        if (a < b) r |= 1;
        if (a <= b) r |= 2;
        if (a > b) r |= 4;
        if (a >= b) r |= 8;
        if (a == b) r |= 16;
        if (a != b) r |= 32;
        return r;
    }
    static int d2iSat(double d) { return (int) d; }
    static long d2lSat(double d) { return (long) d; }
    static int f2iSat(float f) { return (int) f; }
    static long f2lSat(float f) { return (long) f; }

    public static void main(String[] args) {
        for (int i = 0; i < 4000; i++) {
            Checks.assertEquals(intDivEdge(Integer.MIN_VALUE, -1), Integer.MIN_VALUE, "INT_MIN / -1");
            Checks.assertEquals(intRemEdge(Integer.MIN_VALUE, -1), 0, "INT_MIN % -1");
            Checks.assertEquals(longDivEdge(Long.MIN_VALUE, -1L), Long.MIN_VALUE, "LONG_MIN / -1");
            Checks.assertEquals(longRemEdge(Long.MIN_VALUE, -1L), 0L, "LONG_MIN % -1");

            Checks.assertEquals(shiftMaskInt(0x12345678, 35), shiftMaskInt(0x12345678, 3), "int shift mod 32");
            Checks.assertEquals(shiftMaskInt(-1, -1), shiftMaskInt(-1, 31), "int neg shift");
            Checks.assertEquals(shiftMaskLong(0x123456789ABCDEF0L, 67), shiftMaskLong(0x123456789ABCDEF0L, 3), "long shift mod 64");
            Checks.assertEquals(shiftMaskLong(-1L, -1), shiftMaskLong(-1L, 63), "long neg shift");

            Checks.assertEquals(nanCmpFloat(Float.NaN, 1.0f), 32, "float NaN cmp");
            Checks.assertEquals(nanCmpFloat(Float.NaN, Float.NaN), 32, "float NaN==NaN");
            Checks.assertEquals(nanCmpFloat(-0.0f, 0.0f), 2 | 8 | 16, "float -0.0 == +0.0");
            Checks.assertEquals(nanCmpDouble(Double.NaN, 1.0), 32, "double NaN cmp");
            Checks.assertEquals(nanCmpDouble(Double.NaN, Double.NaN), 32, "double NaN==NaN");
            Checks.assertEquals(nanCmpDouble(-0.0, 0.0), 2 | 8 | 16, "double -0.0 == +0.0");

            Checks.assertEquals(d2iSat(Double.NaN), 0, "d2i NaN");
            Checks.assertEquals(d2iSat(Double.POSITIVE_INFINITY), Integer.MAX_VALUE, "d2i +Inf");
            Checks.assertEquals(d2iSat(Double.NEGATIVE_INFINITY), Integer.MIN_VALUE, "d2i -Inf");
            Checks.assertEquals(d2lSat(Double.NaN), 0L, "d2l NaN");
            Checks.assertEquals(d2lSat(Double.POSITIVE_INFINITY), Long.MAX_VALUE, "d2l +Inf");
            Checks.assertEquals(d2lSat(Double.NEGATIVE_INFINITY), Long.MIN_VALUE, "d2l -Inf");
            Checks.assertEquals(f2iSat(Float.NaN), 0, "f2i NaN");
            Checks.assertEquals(f2iSat(Float.POSITIVE_INFINITY), Integer.MAX_VALUE, "f2i +Inf");
            Checks.assertEquals(f2lSat(Float.NEGATIVE_INFINITY), Long.MIN_VALUE, "f2l -Inf");
        }
        System.out.println("JVMS.6.5.ARITH_EDGE_JIT_PARITY passed");
    }
}
