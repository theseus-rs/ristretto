import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Math.clamp (JDK 21+)
        Checks.assertEquals(Math.clamp(5L, 1, 10), 5, "clamp long->int inside");
        Checks.assertEquals(Math.clamp(-100L, 1, 10), 1, "clamp low");
        Checks.assertEquals(Math.clamp(100L, 1, 10), 10, "clamp high");
        Checks.assertEquals(Math.clamp(50L, 0L, 100L), 50L, "clamp long");
        Checks.assertEquals(Double.doubleToRawLongBits(Math.clamp(1.5, 0.0, 1.0)), Double.doubleToRawLongBits(1.0), "clamp double");
        Checks.assertTrue(Double.isNaN(Math.clamp(Double.NaN, 0.0, 1.0)), "clamp NaN");
        Checks.assertThrows(IllegalArgumentException.class, () -> Math.clamp(5L, 10, 1), "clamp min > max");

        // divideExact, floorDivExact, ceilDiv, ceilMod, unsignedMultiplyHigh
        Checks.assertEquals(Math.divideExact(10, 3), 3, "divideExact");
        Checks.assertThrows(ArithmeticException.class, () -> Math.divideExact(Integer.MIN_VALUE, -1), "divideExact overflow");
        Checks.assertThrows(ArithmeticException.class, () -> Math.floorDivExact(Long.MIN_VALUE, -1L), "floorDivExact overflow");
        Checks.assertEquals(Math.ceilDiv(7, 3), 3, "ceilDiv(7,3)");
        Checks.assertEquals(Math.ceilDiv(-7, 3), -2, "ceilDiv(-7,3)");
        Checks.assertEquals(Math.ceilMod(7, 3), -2, "ceilMod(7,3)");
        Checks.assertEquals(Math.unsignedMultiplyHigh(-1L, -1L), -2L, "unsignedMultiplyHigh(max, max)");
        Checks.assertEquals(Math.fma(2.0, 3.0, 4.0), 10.0, "fma");

        System.out.println("API.LANG.MATH_CLAMP_AND_EXACT passed");
    }
}
