import java.math.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        BigInteger n = new BigInteger("1000000000000000000000000000007");
        BigInteger[] sr = n.sqrtAndRemainder();
        Checks.assertEquals(sr[0], new BigInteger("1000000000000000"), "BigInteger sqrt");
        Checks.assertEquals(sr[1], BigInteger.valueOf(7), "BigInteger sqrt remainder");
        Checks.assertThrows(ArithmeticException.class, () -> BigInteger.valueOf(-1).sqrt(), "negative BigInteger sqrt");

        BigDecimal two = BigDecimal.valueOf(2);
        BigDecimal root2 = two.sqrt(new MathContext(20, RoundingMode.HALF_EVEN));
        Checks.assertEquals(root2.toPlainString(), "1.4142135623730950488", "BigDecimal sqrt(2) 20 digits");
        Checks.assertEquals(new BigDecimal("1.44").sqrt(MathContext.UNLIMITED).toPlainString(), "1.2", "exact BigDecimal sqrt");

        System.out.println("API.MATH.BIG_SQRT_AND_MODERN passed");
    }
}
