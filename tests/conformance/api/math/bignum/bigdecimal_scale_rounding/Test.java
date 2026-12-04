import java.math.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        BigDecimal pos = new BigDecimal("2.5");
        BigDecimal neg = new BigDecimal("-2.5");
        Checks.assertEquals(pos.setScale(0, RoundingMode.UP).toString(), "3", "UP +2.5");
        Checks.assertEquals(neg.setScale(0, RoundingMode.UP).toString(), "-3", "UP -2.5");
        Checks.assertEquals(pos.setScale(0, RoundingMode.DOWN).toString(), "2", "DOWN +2.5");
        Checks.assertEquals(neg.setScale(0, RoundingMode.CEILING).toString(), "-2", "CEILING -2.5");
        Checks.assertEquals(neg.setScale(0, RoundingMode.FLOOR).toString(), "-3", "FLOOR -2.5");
        Checks.assertEquals(pos.setScale(0, RoundingMode.HALF_UP).toString(), "3", "HALF_UP 2.5");
        Checks.assertEquals(pos.setScale(0, RoundingMode.HALF_DOWN).toString(), "2", "HALF_DOWN 2.5");
        Checks.assertEquals(pos.setScale(0, RoundingMode.HALF_EVEN).toString(), "2", "HALF_EVEN 2.5");
        Checks.assertEquals(new BigDecimal("3.5").setScale(0, RoundingMode.HALF_EVEN).toString(), "4", "HALF_EVEN 3.5");
        Checks.assertThrows(ArithmeticException.class, () -> pos.setScale(0, RoundingMode.UNNECESSARY), "UNNECESSARY throws");

        // compareTo vs equals
        BigDecimal a = new BigDecimal("1.50");
        BigDecimal b = new BigDecimal("1.5");
        Checks.assertEquals(a.compareTo(b), 0, "compareTo ignores scale");
        Checks.assertFalse(a.equals(b), "equals checks scale");
        Checks.assertEquals(a.stripTrailingZeros(), b, "stripTrailingZeros");

        // Non-terminating decimal expansion throws ArithmeticException without MathContext/RoundingMode
        Checks.assertThrows(ArithmeticException.class, () -> BigDecimal.ONE.divide(BigDecimal.valueOf(3)), "1/3 non-terminating");
        Checks.assertEquals(BigDecimal.ONE.divide(BigDecimal.valueOf(3), new MathContext(6, RoundingMode.HALF_UP)).toPlainString(), "0.333333", "divide MathContext");

        System.out.println("API.MATH.BIGDECIMAL_SCALE_ROUNDING passed");
    }
}
