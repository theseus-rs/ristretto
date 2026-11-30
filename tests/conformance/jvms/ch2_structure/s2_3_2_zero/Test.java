public class Test {
    public static void main(String[] args) {
        double pz = 0.0d, nz = -0.0d;
        if (!(pz == nz)) throw new AssertionError("+0 == -0");
        if (Double.doubleToRawLongBits(pz) == Double.doubleToRawLongBits(nz)) throw new AssertionError("raw bits");
        if (1.0d / pz != Double.POSITIVE_INFINITY || 1.0d / nz != Double.NEGATIVE_INFINITY) {
            throw new AssertionError("signed zero division");
        }
        float fpz = 0.0f, fnz = -0.0f;
        if (!(fpz == fnz) || 1.0f / fpz != Float.POSITIVE_INFINITY || 1.0f / fnz != Float.NEGATIVE_INFINITY) {
            throw new AssertionError("float signed zero");
        }
        System.out.println("JVMS.2.3.2.ZERO passed");
    }
}
