/**
 * Verifies IEEE 754 floating-point edge cases under hot JIT compilation for both float and double:
 * NaN ordered/unordered comparisons and branch inversions, signed zero (+0.0 vs -0.0) sign-bit
 * preservation, subnormals (gradual underflow), frem/drem, Math.min/max/sqrt, and float/double
 * to int/long saturation conversions.
 */
public class Test {
    private static int cmpOrderedDouble(double a, double b) {
        int mask = 0;
        if (a < b) mask |= 1;
        if (a <= b) mask |= 2;
        if (a > b) mask |= 4;
        if (a >= b) mask |= 8;
        if (a == b) mask |= 16;
        if (a != b) mask |= 32;
        if (!(a < b)) mask |= 64;
        if (!(a >= b)) mask |= 128;
        return mask;
    }

    private static int cmpOrderedFloat(float a, float b) {
        int mask = 0;
        if (a < b) mask |= 1;
        if (a <= b) mask |= 2;
        if (a > b) mask |= 4;
        if (a >= b) mask |= 8;
        if (a == b) mask |= 16;
        if (a != b) mask |= 32;
        if (!(a < b)) mask |= 64;
        if (!(a >= b)) mask |= 128;
        return mask;
    }

    private static long evalDoubleEdges(double a, double b) {
        long h = 0;
        h = h * 31L + Double.doubleToLongBits(a + b);
        h = h * 31L + Double.doubleToLongBits(a - b);
        h = h * 31L + Double.doubleToLongBits(a * b);
        h = h * 31L + Double.doubleToLongBits(a / b);
        h = h * 31L + Double.doubleToLongBits(a % b);
        h = h * 31L + Double.doubleToLongBits(-a);
        h = h * 31L + Double.doubleToLongBits(Math.min(a, b));
        h = h * 31L + Double.doubleToLongBits(Math.max(a, b));
        h = h * 31L + Double.doubleToLongBits(Math.sqrt(a));
        h = h * 31L + cmpOrderedDouble(a, b);
        h = h * 31L + Double.compare(a, b);
        h = h * 31L + ((int) a);
        h = h * 31L + ((long) a);
        return h;
    }

    private static long evalFloatEdges(float a, float b) {
        long h = 0;
        h = h * 31L + Float.floatToIntBits(a + b);
        h = h * 31L + Float.floatToIntBits(a - b);
        h = h * 31L + Float.floatToIntBits(a * b);
        h = h * 31L + Float.floatToIntBits(a / b);
        h = h * 31L + Float.floatToIntBits(a % b);
        h = h * 31L + Float.floatToIntBits(-a);
        h = h * 31L + Float.floatToIntBits(Math.min(a, b));
        h = h * 31L + Float.floatToIntBits(Math.max(a, b));
        h = h * 31L + cmpOrderedFloat(a, b);
        h = h * 31L + Float.compare(a, b);
        h = h * 31L + ((int) a);
        h = h * 31L + ((long) a);
        return h;
    }

    private static long subnormalDoubleStep(double start) {
        double v = start;
        long bits = 0;
        for (int i = 0; i < 16; i++) {
            v = v * 0.5;
            bits = bits * 31L + Double.doubleToLongBits(v);
        }
        return bits;
    }

    private static long subnormalFloatStep(float start) {
        float v = start;
        long bits = 0;
        for (int i = 0; i < 16; i++) {
            v = v * 0.5f;
            bits = bits * 31L + Float.floatToIntBits(v);
        }
        return bits;
    }

    public static void main(String[] args) {
        double[] dVals = new double[] {
                0.0, -0.0, 1.0, -1.0,
                Double.MIN_VALUE, -Double.MIN_VALUE,
                Double.MIN_NORMAL, Double.MIN_NORMAL * 0.5,
                Double.MAX_VALUE, -Double.MAX_VALUE,
                Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY,
                Double.NaN, Double.longBitsToDouble(0x7ff8000000001234L)
        };
        float[] fVals = new float[] {
                0.0f, -0.0f, 1.0f, -1.0f,
                Float.MIN_VALUE, -Float.MIN_VALUE,
                Float.MIN_NORMAL, Float.MIN_NORMAL * 0.5f,
                Float.MAX_VALUE, -Float.MAX_VALUE,
                Float.POSITIVE_INFINITY, Float.NEGATIVE_INFINITY,
                Float.NaN, Float.intBitsToFloat(0x7fc00123)
        };

        long dHash = 0;
        long fHash = 0;
        long dSub = 0;
        long fSub = 0;
        for (int iter = 0; iter < 120; iter++) {
            for (int i = 0; i < dVals.length; i++) {
                for (int j = 0; j < dVals.length; j++) {
                    dHash ^= evalDoubleEdges(dVals[i], dVals[j]);
                }
            }
            for (int i = 0; i < fVals.length; i++) {
                for (int j = 0; j < fVals.length; j++) {
                    fHash ^= evalFloatEdges(fVals[i], fVals[j]);
                }
            }
            dSub ^= subnormalDoubleStep(Double.MIN_NORMAL);
            fSub ^= subnormalFloatStep(Float.MIN_NORMAL);
        }

        // Explicit signed-zero sign-bit checks after JIT warm-up.
        long negZeroPlusNegZero = Double.doubleToLongBits((-0.0) + (-0.0));
        long posZeroPlusNegZero = Double.doubleToLongBits((+0.0) + (-0.0));
        long minSignedZero = Double.doubleToLongBits(Math.min(+0.0, -0.0));
        long maxSignedZero = Double.doubleToLongBits(Math.max(+0.0, -0.0));
        int fMinSignedZero = Float.floatToIntBits(Math.min(+0.0f, -0.0f));
        int fMaxSignedZero = Float.floatToIntBits(Math.max(+0.0f, -0.0f));

        System.out.println("DHASH:" + dHash + " FHASH:" + fHash);
        System.out.println("DSUB:" + dSub + " FSUB:" + fSub);
        System.out.println("SZ:" + Long.toHexString(negZeroPlusNegZero)
                + "," + Long.toHexString(posZeroPlusNegZero)
                + "," + Long.toHexString(minSignedZero)
                + "," + Long.toHexString(maxSignedZero)
                + "," + Integer.toHexString(fMinSignedZero)
                + "," + Integer.toHexString(fMaxSignedZero));
    }
}
