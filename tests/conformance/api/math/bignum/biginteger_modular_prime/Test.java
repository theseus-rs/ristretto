import java.math.BigInteger;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // Small RSA-like encrypt/decrypt round-trip using modPow and modInverse
        BigInteger p = BigInteger.valueOf(1000003L);
        BigInteger q = BigInteger.valueOf(1000033L);
        Checks.assertTrue(p.isProbablePrime(100) && q.isProbablePrime(100), "p and q probable primes");
        Checks.assertEquals(p.nextProbablePrime(), BigInteger.valueOf(1000033L), "nextProbablePrime");

        BigInteger n = p.multiply(q);
        BigInteger phi = p.subtract(BigInteger.ONE).multiply(q.subtract(BigInteger.ONE));
        BigInteger e = BigInteger.valueOf(65537L);
        BigInteger d = e.modInverse(phi);
        Checks.assertEquals(e.multiply(d).mod(phi), BigInteger.ONE, "e*d == 1 mod phi");

        BigInteger msg = BigInteger.valueOf(314159265358L);
        BigInteger cipher = msg.modPow(e, n);
        BigInteger plain = cipher.modPow(d, n);
        Checks.assertEquals(plain, msg, "modPow RSA round-trip");

        // Negative exponent modPow uses modular inverse
        Checks.assertEquals(e.modPow(BigInteger.valueOf(-1), phi), d, "modPow(-1) == modInverse");
        Checks.assertThrows(ArithmeticException.class, () -> BigInteger.valueOf(6).modInverse(BigInteger.valueOf(9)), "non-coprime modInverse");

        System.out.println("API.MATH.BIGINTEGER_MODULAR_PRIME passed");
    }
}
