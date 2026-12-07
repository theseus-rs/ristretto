import java.util.Random;
import java.util.SplittableRandom;
import java.util.random.RandomGenerator;
import java.util.random.RandomGeneratorFactory;

public class Test {
    public static void main(String[] args) {
        Random r1 = new Random(123456L);
        Random r2 = new Random(123456L);
        System.out.println("RANDOM_DET:" + (r1.nextLong() == r2.nextLong() && r1.nextDouble() == r2.nextDouble()));

        SplittableRandom sr = new SplittableRandom(987654L);
        SplittableRandom child = sr.split();
        System.out.println("SPLIT:" + sr.nextLong() + "|" + child.nextLong());

        RandomGenerator l64 = RandomGeneratorFactory.of("L64X128MixRandom").create(42L);
        RandomGenerator xos = RandomGeneratorFactory.of("Xoshiro256PlusPlus").create(42L);
        System.out.println("L64:" + l64.nextLong() + "|" + l64.nextInt(1000));
        System.out.println("XOS:" + xos.nextLong() + "|" + xos.nextInt(1000));
        long count = RandomGeneratorFactory.all().count();
        System.out.println("FACTORIES_GT_5:" + (count > 5));
    }
}
