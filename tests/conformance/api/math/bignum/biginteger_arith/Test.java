import java.math.BigInteger;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        BigInteger a = new BigInteger("123456789012345678901234567890");
        BigInteger b = new BigInteger("98765432109876543210");
        BigInteger[] qr = a.divideAndRemainder(b);
        Checks.assertEquals(qr[0].multiply(b).add(qr[1]), a, "q*b + r == a");
        Checks.assertEquals(BigInteger.valueOf(1071).gcd(BigInteger.valueOf(462)), BigInteger.valueOf(21), "gcd");

        // Bit ops
        BigInteger bits = BigInteger.ZERO.setBit(100).setBit(0).flipBit(10);
        Checks.assertTrue(bits.testBit(100) && bits.testBit(10) && bits.testBit(0), "setBit/flipBit/testBit");
        Checks.assertEquals(bits.bitCount(), 3, "bitCount");
        Checks.assertEquals(bits.bitLength(), 101, "bitLength");
        Checks.assertEquals(bits.shiftRight(10).and(BigInteger.ONE), BigInteger.ONE, "shiftRight");

        // Signed byte[] round-trip
        BigInteger neg = a.negate();
        Checks.assertEquals(new BigInteger(neg.toByteArray()), neg, "negative toByteArray round-trip");
        Checks.assertEquals(new BigInteger(1, a.toByteArray()), a, "unsigned magnitude round-trip");
        Checks.assertThrows(ArithmeticException.class, () -> a.divide(BigInteger.ZERO), "div by zero");

        System.out.println("API.MATH.BIGINTEGER_ARITH passed");
    }
}
