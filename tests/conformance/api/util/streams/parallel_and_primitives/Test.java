import java.util.*;
import java.util.stream.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        long parSum = LongStream.rangeClosed(1, 10_000).parallel().sum();
        Checks.assertEquals(parSum, 50_005_000L, "parallel LongStream sum");

        IntSummaryStatistics stats = IntStream.range(1, 101).parallel().summaryStatistics();
        Checks.assertEquals(stats.getCount(), 100L, "count");
        Checks.assertEquals(stats.getMin(), 1, "min");
        Checks.assertEquals(stats.getMax(), 100, "max");
        Checks.assertEquals(stats.getSum(), 5050L, "sum");

        double dSum = DoubleStream.of(1.5, 2.5, 3.0, 4.0).sum();
        Checks.assertEquals(Double.doubleToRawLongBits(dSum), Double.doubleToRawLongBits(11.0), "DoubleStream sum");

        List<Integer> ordered = IntStream.range(0, 50).parallel()
            .filter(i -> i % 5 == 0)
            .boxed()
            .collect(Collectors.toList());
        Checks.assertEquals(ordered.toString(), "[0, 5, 10, 15, 20, 25, 30, 35, 40, 45]", "parallel encounter order preserved");

        System.out.println("API.STREAM.PARALLEL_AND_PRIMITIVES passed");
    }
}
