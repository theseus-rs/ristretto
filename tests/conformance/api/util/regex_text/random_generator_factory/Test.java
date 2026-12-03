import java.util.random.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        RandomGeneratorFactory<RandomGenerator> lxm = RandomGeneratorFactory.of("L64X128MixRandom");
        Checks.assertTrue(lxm.isSplittable(), "L64X128MixRandom isSplittable");
        RandomGenerator g1 = lxm.create(42L);
        RandomGenerator g2 = lxm.create(42L);
        for (int i = 0; i < 10; i++) {
            Checks.assertEquals(g1.nextLong(), g2.nextLong(), "L64X128MixRandom deterministic");
        }

        RandomGeneratorFactory<RandomGenerator> xosh = RandomGeneratorFactory.of("Xoshiro256PlusPlus");
        Checks.assertTrue(xosh.isJumpable(), "Xoshiro256PlusPlus isJumpable");
        RandomGenerator.JumpableGenerator jg = (RandomGenerator.JumpableGenerator) xosh.create(7L);
        RandomGenerator copy = jg.copyAndJump();
        Checks.assertTrue(copy != jg, "copyAndJump distinct");
        long a = jg.nextLong();
        long b = copy.nextLong();
        Checks.assertTrue(a != b, "jumped stream differs");

        long totalAlgs = RandomGeneratorFactory.all().count();
        Checks.assertTrue(totalAlgs >= 8, "at least 8 standard RNG algorithms");

        System.out.println("API.TEXT.RANDOM_GENERATOR_FACTORY passed");
    }
}
