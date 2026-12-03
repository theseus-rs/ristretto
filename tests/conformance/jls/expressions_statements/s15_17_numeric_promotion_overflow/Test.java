import support.Checks;

public class Test {
    static int zero() { return 0; }
    static long zeroL() { return 0L; }

    public static void main(String[] args) {
        // Two's complement overflow wraparound
        Checks.assertEquals(Integer.MAX_VALUE + 1, Integer.MIN_VALUE, "int max + 1");
        Checks.assertEquals(Integer.MIN_VALUE - 1, Integer.MAX_VALUE, "int min - 1");
        Checks.assertEquals(-Integer.MIN_VALUE, Integer.MIN_VALUE, "-INT_MIN");
        Checks.assertEquals(Long.MAX_VALUE + 1L, Long.MIN_VALUE, "long max + 1");
        Checks.assertEquals(-Long.MIN_VALUE, Long.MIN_VALUE, "-LONG_MIN");

        // Sub-int binary numeric promotion
        byte b1 = 100, b2 = 100;
        Checks.assertEquals(b1 + b2, 200, "byte+byte promotes to int");
        char c1 = 60000, c2 = 10000;
        Checks.assertEquals(c1 + c2, 70000, "char+char promotes to int");
        short s1 = -1;
        Checks.assertEquals(~s1, 0, "~(-1) == 0");

        // Remainder sign follows dividend
        Checks.assertEquals(-7 % 3, -1, "-7 % 3");
        Checks.assertEquals(7 % -3, 1, "7 % -3");
        Checks.assertEquals(-7 % -3, -1, "-7 % -3");

        // Divide and remainder by zero throw ArithmeticException
        Checks.assertThrows(ArithmeticException.class, () -> { int x = 1 / zero(); }, "int / 0");
        Checks.assertThrows(ArithmeticException.class, () -> { int x = 1 % zero(); }, "int % 0");
        Checks.assertThrows(ArithmeticException.class, () -> { long x = 1L / zeroL(); }, "long / 0L");
        Checks.assertThrows(ArithmeticException.class, () -> { long x = 1L % zeroL(); }, "long % 0L");

        System.out.println("JLS.15.17.NUMERIC_PROMOTION_OVERFLOW passed");
    }
}
