public class Test {
    public static void main(String[] args) {
        double nan = Double.NaN, pinf = Double.POSITIVE_INFINITY, ninf = Double.NEGATIVE_INFINITY;
        if ((int) nan != 0 || (long) nan != 0L) throw new AssertionError("NaN");
        if ((int) pinf != Integer.MAX_VALUE || (int) ninf != Integer.MIN_VALUE) throw new AssertionError("int sat");
        if ((long) pinf != Long.MAX_VALUE || (long) ninf != Long.MIN_VALUE) throw new AssertionError("long sat");
        char ch = (char) -1;
        if ((int) ch != 65535 || (short) ch != -1) throw new AssertionError("char sign");
        System.out.println("JLS.5.1.NARROWING_WIDENING passed");
    }
}
