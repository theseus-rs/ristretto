public class Test {
    public static void main(String[] args) {
        double nan = Double.NaN;
        double pinf = Double.POSITIVE_INFINITY;
        double ninf = Double.NEGATIVE_INFINITY;
        if (nan == nan || !(nan != nan)) throw new AssertionError("NaN equality");
        if (!Double.isInfinite(pinf) || !Double.isInfinite(ninf) || !(ninf < 0.0 && 0.0 < pinf)) {
            throw new AssertionError("infinity order");
        }
        if (!Double.isNaN(pinf - pinf) || !Double.isNaN(0.0 / 0.0)) throw new AssertionError("NaN ops");
        System.out.println("JVMS.2.3.2 passed");
    }
}
