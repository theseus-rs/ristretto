public class Test {
    private static int intDiv(int a, int b) { return a / b; }
    private static int intRem(int a, int b) { return a % b; }
    private static long longDiv(long a, long b) { return a / b; }
    private static long longRem(long a, long b) { return a % b; }
    private static int shiftMix(int v, int s) { return ((v << s) ^ (v >> s) ^ (v >>> s)); }
    private static long longShiftMix(long v, int s) { return ((v << s) ^ (v >> s) ^ (v >>> s)); }
    private static double fpEdge(double a, double b) {
        double sum = a + b;
        double prod = a * b;
        return Double.isNaN(sum) ? -999.0 : (sum - prod);
    }

    public static void main(String[] args) {
        int id = 0, ir = 0, sm = 0, divZero = 0;
        long ld = 0, lr = 0, lsm = 0;
        long fpBits = 0;
        for (int i = 0; i < 5000; i++) {
            id = intDiv(Integer.MIN_VALUE, -1);
            ir = intRem(Integer.MIN_VALUE, -1);
            ld = longDiv(Long.MIN_VALUE, -1L);
            lr = longRem(Long.MIN_VALUE, -1L);
            sm ^= shiftMix(0xF00DCAFE, i);
            lsm ^= longShiftMix(0xF00DCAFEBABE1234L, i);
            if ((i & 511) == 0) {
                try {
                    intDiv(i, 0);
                } catch (ArithmeticException e) {
                    divZero++;
                }
                try {
                    longDiv(i, 0L);
                } catch (ArithmeticException e) {
                    divZero++;
                }
            }
            fpBits ^= Double.doubleToRawLongBits(fpEdge(-0.0, -0.0));
            fpBits ^= Double.doubleToRawLongBits(fpEdge(Double.NaN, 1.0));
            fpBits ^= Double.doubleToRawLongBits(fpEdge(Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY));
            fpBits ^= Double.doubleToRawLongBits(fpEdge(Double.MIN_VALUE, 0.5));
        }
        System.out.println("IDIV_MIN:" + id + " IREM_MIN:" + ir);
        System.out.println("LDIV_MIN:" + ld + " LREM_MIN:" + lr);
        System.out.println("SHIFT:" + sm + " LSHIFT:" + lsm);
        System.out.println("DIVZERO:" + divZero + " FP:" + fpBits);
        System.out.println("NEGZERO:" + Long.toHexString(Double.doubleToRawLongBits(-0.0 + -0.0)));
    }
}
