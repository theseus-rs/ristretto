import java.util.*;
import java.util.stream.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        // JEP 485 Stream.gather & built-in Gatherers
        List<List<Integer>> fixed = Stream.of(1, 2, 3, 4, 5)
            .gather(Gatherers.windowFixed(2))
            .toList();
        Checks.assertEquals(fixed.toString(), "[[1, 2], [3, 4], [5]]", "windowFixed");

        List<List<Integer>> sliding = Stream.of(1, 2, 3, 4)
            .gather(Gatherers.windowSliding(3))
            .toList();
        Checks.assertEquals(sliding.toString(), "[[1, 2, 3], [2, 3, 4]]", "windowSliding");

        List<Integer> scanned = Stream.of(1, 2, 3, 4)
            .gather(Gatherers.scan(() -> 0, Integer::sum))
            .toList();
        Checks.assertEquals(scanned.toString(), "[1, 3, 6, 10]", "scan");

        String folded = Stream.of("a", "b", "c")
            .gather(Gatherers.fold(() -> "", (acc, s) -> acc + s))
            .findFirst().orElseThrow();
        Checks.assertEquals(folded, "abc", "fold");

        // Custom sequential Gatherer (deduplicate consecutive elements)
        Gatherer<Integer, int[], Integer> dedupConsecutive = Gatherer.ofSequential(
            () -> new int[]{Integer.MIN_VALUE},
            (state, elem, downstream) -> {
                if (elem != state[0]) {
                    state[0] = elem;
                    return downstream.push(elem);
                }
                return true;
            }
        );
        List<Integer> deduped = Stream.of(1, 1, 2, 2, 2, 3, 1, 1).gather(dedupConsecutive).toList();
        Checks.assertEquals(deduped.toString(), "[1, 2, 3, 1]", "custom sequential Gatherer");

        // Collectors.teeing & Stream.mapMulti & immutable Stream.toList
        String tee = Stream.of(2, 4, 6).collect(Collectors.teeing(
            Collectors.summingInt(Integer::intValue),
            Collectors.counting(),
            (sum, cnt) -> sum + "/" + cnt
        ));
        Checks.assertEquals(tee, "12/3", "Collectors.teeing");

        List<Integer> multi = Stream.of(1, 2, 3)
            .<Integer>mapMulti((n, consumer) -> { consumer.accept(n); consumer.accept(n * 10); })
            .toList();
        Checks.assertEquals(multi.toString(), "[1, 10, 2, 20, 3, 30]", "mapMulti");
        Checks.assertThrows(UnsupportedOperationException.class, () -> multi.add(99), "Stream.toList is unmodifiable");

        System.out.println("API.STREAM.GATHERERS_AND_MODERN passed");
    }
}
