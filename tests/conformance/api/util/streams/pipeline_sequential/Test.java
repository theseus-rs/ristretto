import java.util.*;
import java.util.stream.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        List<Integer> res = Arrays.asList(5, 3, 1, 4, 2, 3, 5).stream()
            .filter(x -> x > 1)
            .distinct()
            .sorted()
            .skip(1)
            .limit(2)
            .map(x -> x * 10)
            .collect(Collectors.toList());
        Checks.assertEquals(res.toString(), "[30, 40]", "chained pipeline");

        List<String> flat = Arrays.asList("a,b", "c", "d,e").stream()
            .flatMap(s -> Arrays.stream(s.split(",")))
            .collect(Collectors.toList());
        Checks.assertEquals(flat.toString(), "[a, b, c, d, e]", "flatMap");

        // Short-circuiting infinite stream
        int first = Stream.iterate(1, n -> n + 1).filter(n -> n * n > 50).findFirst().get();
        Checks.assertEquals(first, 8, "infinite stream short-circuit");

        Checks.assertTrue(Arrays.asList(2, 4, 6).stream().allMatch(n -> (n & 1) == 0), "allMatch");
        Checks.assertTrue(Arrays.asList(1, 2, 3).stream().anyMatch(n -> n == 2), "anyMatch");
        Checks.assertTrue(Arrays.asList(1, 3, 5).stream().noneMatch(n -> (n & 1) == 0), "noneMatch");
        Checks.assertEquals(Arrays.asList(1, 2, 3, 4).stream().reduce(0, Integer::sum).intValue(), 10, "reduce");
        Checks.assertEquals(Arrays.asList(7, 2, 9, 4).stream().min(Integer::compareTo).get().intValue(), 2, "min");
        Checks.assertEquals(Arrays.asList(7, 2, 9, 4).stream().max(Integer::compareTo).get().intValue(), 9, "max");

        // Consumed stream reuse throws IllegalStateException
        Stream<String> s = Stream.of("x");
        Checks.assertEquals(s.count(), 1L, "count");
        Checks.assertThrows(IllegalStateException.class, s::count, "reusing consumed stream throws ISE");

        System.out.println("API.STREAM.PIPELINE_SEQUENTIAL passed");
    }
}
