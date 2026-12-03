import java.util.*;
import java.util.stream.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        List<Integer> taken = Stream.of(1, 2, 3, 10, 4, 5).takeWhile(x -> x < 5).collect(Collectors.toList());
        Checks.assertEquals(taken.toString(), "[1, 2, 3]", "takeWhile");

        List<Integer> dropped = Stream.of(1, 2, 3, 10, 4, 5).dropWhile(x -> x < 5).collect(Collectors.toList());
        Checks.assertEquals(dropped.toString(), "[10, 4, 5]", "dropWhile");

        List<Integer> iter = Stream.iterate(1, n -> n <= 16, n -> n * 2).collect(Collectors.toList());
        Checks.assertEquals(iter.toString(), "[1, 2, 4, 8, 16]", "3-arg iterate");

        Checks.assertEquals(Stream.ofNullable(null).count(), 0L, "ofNullable null");
        Checks.assertEquals(Stream.ofNullable("ok").count(), 1L, "ofNullable present");

        Checks.assertEquals(Optional.<String>empty().or(() -> Optional.of("alt")).get(), "alt", "Optional.or");
        Checks.assertTrue(Optional.empty().isEmpty(), "Optional.isEmpty");
        Checks.assertEquals(Optional.of("v").stream().collect(Collectors.toList()).toString(), "[v]", "Optional.stream");

        Map<Integer, List<String>> filtered = Stream.of("a", "bb", "cc", "ddd")
            .collect(Collectors.groupingBy(String::length, TreeMap::new, Collectors.filtering(s -> !s.startsWith("c"), Collectors.toList())));
        Checks.assertEquals(filtered.toString(), "{1=[a], 2=[bb], 3=[ddd]}", "Collectors.filtering");

        List<Integer> flatMapped = Stream.of(List.of(1, 2), List.of(3))
            .collect(Collectors.flatMapping(List::stream, Collectors.toList()));
        Checks.assertEquals(flatMapped.toString(), "[1, 2, 3]", "Collectors.flatMapping");

        System.out.println("API.STREAM.JDK11_PLUS_OPERATIONS passed");
    }
}
