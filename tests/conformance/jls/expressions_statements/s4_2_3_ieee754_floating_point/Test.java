import support.Checks;

public class Test {
    public static void main(String[] args) {
        double pz = 0.0, nz = -0.0;
        Checks.assertTrue(pz == nz, "+0.0 == -0.0");
        Checks.assertEquals(Double.doubleToRawLongBits(pz), 0L, "+0.0 bits");
        Checks.assertEquals(Double.doubleToRawLongBits(nz), Long.MIN_VALUE, "-0.0 bits");
        Checks.assertTrue(Double.isInfinite(1.0 / pz) && (1.0 / pz) > 0, "1/+0 = +Inf");
        Checks.assertTrue(Double.isInfinite(1.0 / nz) && (1.0 / nz) < 0, "1/-0 = -Inf");
        Checks.assertTrue(Double.isNaN(0.0 / 0.0), "0/0 = NaN");
        Checks.assertTrue(Double.isNaN(Double.POSITIVE_INFINITY - Double.POSITIVE_INFINITY), "Inf - Inf = NaN");
        Checks.assertTrue(Double.isNaN(Double.POSITIVE_INFINITY * 0.0), "Inf * 0 = NaN");

        // Subnormals and gradual underflow
        double minSub = Double.MIN_VALUE;
        Checks.assertTrue(minSub > 0.0, "MIN_VALUE > 0");
        Checks.assertTrue(minSub / 2.0 == 0.0, "MIN_VALUE / 2 underflows to 0.0");
        Checks.assertEquals(Double.doubleToRawLongBits(-minSub / 2.0), Long.MIN_VALUE, "-MIN_VALUE/2 -> -0.0");

        float fMinSub = Float.MIN_VALUE;
        Checks.assertTrue(fMinSub > 0.0f && fMinSub / 2.0f == 0.0f, "float gradual underflow");

        // IEEE-754 remainder (truncated quotient, unlike IEEEremainder)
        Checks.assertEquals(Double.doubleToRawLongBits(5.5 % 2.0), Double.doubleToRawLongBits(1.5), "5.5 % 2.0");
        Checks.assertEquals(Double.doubleToRawLongBits(-5.5 % 2.0), Double.doubleToRawLongBits(-1.5), "-5.5 % 2.0");
        Checks.assertTrue(Double.isNaN(5.0 % 0.0), "5.0 % 0.0 = NaN");
        Checks.assertTrue(Double.isNaN(Double.POSITIVE_INFINITY % 2.0), "Inf % 2.0 = NaN");
        Checks.assertEquals(Double.doubleToRawLongBits(5.0 % Double.POSITIVE_INFINITY), Double.doubleToRawLongBits(5.0), "5 % Inf = 5");

        // Double.compare / Float.compare total order (-0.0 < +0.0, NaN > +Inf)
        Checks.assertTrue(Double.compare(nz, pz) < 0, "Double.compare(-0.0, +0.0) < 0");
        Checks.assertTrue(Double.compare(Double.NaN, Double.POSITIVE_INFINITY) > 0, "NaN > +Inf in compare");
        Checks.assertEquals(Double.compare(Double.NaN, Double.NaN), 0, "NaN == NaN in compare");

        System.out.println("JLS.4.2.3.IEEE754_FLOATING_POINT passed");
    }
}
