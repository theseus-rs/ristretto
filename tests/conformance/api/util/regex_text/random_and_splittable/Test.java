import java.util.*;
import java.util.concurrent.ThreadLocalRandom;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        Random r1 = new Random(123456789L);
        Random r2 = new Random(123456789L);
        for (int i = 0; i < 20; i++) {
            Checks.assertEquals(r1.nextInt(), r2.nextInt(), "Random deterministic nextInt");
            Checks.assertEquals(r1.nextLong(), r2.nextLong(), "Random deterministic nextLong");
            Checks.assertEquals(Double.doubleToRawLongBits(r1.nextGaussian()), Double.doubleToRawLongBits(r2.nextGaussian()), "nextGaussian");
        }
        Checks.assertThrows(IllegalArgumentException.class, () -> r1.nextInt(0), "nextInt(0) throws IAE");

        SplittableRandom sr1 = new SplittableRandom(98765L);
        SplittableRandom sr2 = new SplittableRandom(98765L);
        SplittableRandom c1 = sr1.split();
        SplittableRandom c2 = sr2.split();
        for (int i = 0; i < 10; i++) {
            Checks.assertEquals(sr1.nextLong(), sr2.nextLong(), "SplittableRandom parent deterministic");
            Checks.assertEquals(c1.nextLong(), c2.nextLong(), "SplittableRandom child deterministic");
        }

        ThreadLocalRandom tlr = ThreadLocalRandom.current();
        for (int i = 0; i < 50; i++) {
            int v = tlr.nextInt(10, 20);
            Checks.assertTrue(v >= 10 && v < 20, "ThreadLocalRandom bounds");
        }
        Checks.assertThrows(UnsupportedOperationException.class, () -> tlr.setSeed(1L), "ThreadLocalRandom.setSeed throws UOE");

        System.out.println("API.TEXT.RANDOM_AND_SPLITTABLE passed");
    }
}
