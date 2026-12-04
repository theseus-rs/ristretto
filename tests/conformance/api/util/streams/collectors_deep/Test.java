import java.util.*;
import java.util.stream.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        List<String> words = Arrays.asList("ant", "ape", "bat", "bear", "cat");

        String joined = words.stream().collect(Collectors.joining(", ", "[", "]"));
        Checks.assertEquals(joined, "[ant, ape, bat, bear, cat]", "joining");

        Map<Character, Long> counts = words.stream()
            .collect(Collectors.groupingBy(w -> w.charAt(0), TreeMap::new, Collectors.counting()));
        Checks.assertEquals(counts.toString(), "{a=2, b=2, c=1}", "groupingBy downstream counting");

        Map<Boolean, List<String>> part = words.stream()
            .collect(Collectors.partitioningBy(w -> w.length() == 3));
        Checks.assertEquals(part.get(Boolean.TRUE).size(), 4, "partition true");
        Checks.assertEquals(part.get(Boolean.FALSE).toString(), "[bear]", "partition false");

        Map<Integer, String> merged = words.stream()
            .collect(Collectors.toMap(String::length, w -> w, (a, b) -> a + "+" + b, TreeMap::new));
        Checks.assertEquals(merged.get(3), "ant+ape+bat+cat", "toMap merge");
        Checks.assertEquals(merged.get(4), "bear", "toMap single");

        // Duplicate key without merger throws IllegalStateException
        Checks.assertThrows(IllegalStateException.class,
            () -> words.stream().collect(Collectors.toMap(String::length, w -> w)),
            "toMap duplicate throws ISE");

        int totalLen = words.stream()
            .collect(Collectors.collectingAndThen(Collectors.summingInt(String::length), s -> s * 2));
        Checks.assertEquals(totalLen, 32, "collectingAndThen");

        System.out.println("API.STREAM.COLLECTORS_DEEP passed");
    }
}
