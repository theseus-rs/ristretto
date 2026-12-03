import support.Checks;

public class Test {
    static void checkClose(double actual, double expected, double eps, String msg) {
        if (Math.abs(actual - expected) > eps) {
            throw new AssertionError(msg + ": expected " + expected + " got " + actual);
        }
    }

    public static void main(String[] args) {
        checkClose(Math.sin(Math.PI / 2.0), 1.0, 1e-15, "sin(pi/2)");
        checkClose(Math.cos(Math.PI), -1.0, 1e-15, "cos(pi)");
        checkClose(Math.atan2(1.0, 1.0), Math.PI / 4.0, 1e-15, "atan2");
        checkClose(Math.hypot(3.0, 4.0), 5.0, 1e-15, "hypot(3,4)");
        checkClose(Math.cbrt(-27.0), -3.0, 1e-15, "cbrt(-27)");
        checkClose(Math.expm1(0.0), 0.0, 1e-15, "expm1(0)");
        checkClose(Math.log1p(Math.E - 1.0), 1.0, 1e-15, "log1p");
        checkClose(Math.log10(1000.0), 3.0, 1e-15, "log10");

        // StrictMath deterministic checks
        Checks.assertEquals(Double.doubleToRawLongBits(StrictMath.floor(-1.2)), Double.doubleToRawLongBits(-2.0), "floor(-1.2)");
        Checks.assertEquals(Double.doubleToRawLongBits(StrictMath.ceil(-1.2)), Double.doubleToRawLongBits(-1.0), "ceil(-1.2)");
        Checks.assertEquals(Double.doubleToRawLongBits(StrictMath.rint(2.5)), Double.doubleToRawLongBits(2.0), "rint ties-to-even 2.5");
        Checks.assertEquals(Double.doubleToRawLongBits(StrictMath.rint(3.5)), Double.doubleToRawLongBits(4.0), "rint ties-to-even 3.5");
        Checks.assertEquals(Math.round(2.5), 3L, "round 2.5");
        Checks.assertEquals(Math.round(-2.5), -2L, "round -2.5");

        // ulp, nextUp, nextDown, scalb, copySign, getExponent
        Checks.assertTrue(Math.nextUp(1.0) == 1.0 + Math.ulp(1.0), "nextUp(1.0)");
        Checks.assertTrue(Math.nextDown(0.0) == -Double.MIN_VALUE, "nextDown(0.0)");
        Checks.assertEquals(Double.doubleToRawLongBits(Math.scalb(1.5, 3)), Double.doubleToRawLongBits(12.0), "scalb");
        Checks.assertEquals(Double.doubleToRawLongBits(Math.copySign(5.0, -0.0)), Double.doubleToRawLongBits(-5.0), "copySign");
        Checks.assertEquals(Math.getExponent(8.0), 3, "getExponent(8.0)");

        // Exact arithmetic overflows
        Checks.assertEquals(Math.addExact(10, 20), 30, "addExact");
        Checks.assertThrows(ArithmeticException.class, () -> Math.addExact(Integer.MAX_VALUE, 1), "addExact overflow");
        Checks.assertThrows(ArithmeticException.class, () -> Math.subtractExact(Integer.MIN_VALUE, 1), "subExact overflow");
        Checks.assertThrows(ArithmeticException.class, () -> Math.multiplyExact(Integer.MAX_VALUE, 2), "mulExact overflow");
        Checks.assertThrows(ArithmeticException.class, () -> Math.negateExact(Long.MIN_VALUE), "negateExact overflow");
        Checks.assertThrows(ArithmeticException.class, () -> Math.toIntExact(Long.MAX_VALUE), "toIntExact overflow");

        System.out.println("API.LANG.MATH_FULL passed");
    }
}
