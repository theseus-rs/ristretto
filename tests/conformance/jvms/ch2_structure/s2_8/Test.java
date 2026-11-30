public class Test {
    static strictfp double strictHalfway(double a, double b) { return a + b; }
    static strictfp float strictFloat(float a, float b) { return a + b; }
    public static void main(String[] args) {
        // Halfway ties-to-even rounding on double & float + signed zero rules
        double tieEven = strictHalfway(1.0, Math.ulp(1.0) / 2.0);
        if (Double.doubleToRawLongBits(tieEven) != Double.doubleToRawLongBits(1.0)) {
            throw new AssertionError("ties-to-even double");
        }
        double negZeroSum = strictHalfway(-0.0, -0.0);
        if (Double.doubleToRawLongBits(negZeroSum) != Long.MIN_VALUE) {
            throw new AssertionError("-0.0 + -0.0 must be -0.0");
        }
        float sub = strictFloat(Float.MIN_VALUE, Float.MIN_VALUE);
        if (Float.floatToRawIntBits(sub) != 2) throw new AssertionError("subnormal float add");
        System.out.println("JVMS.2.8 passed");
    }
}
