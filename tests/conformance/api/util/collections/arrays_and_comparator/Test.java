import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        int[] a = new int[]{9, 1, 5, 3, 7, 2, 8, 4, 6};
        Arrays.parallelSort(a);
        Checks.assertEquals(Arrays.toString(a), "[1, 2, 3, 4, 5, 6, 7, 8, 9]", "parallelSort");
        Checks.assertEquals(Arrays.binarySearch(a, 6), 5, "binarySearch");

        int[] copy = Arrays.copyOfRange(a, 2, 5);
        Checks.assertEquals(Arrays.toString(copy), "[3, 4, 5]", "copyOfRange");

        int[] pref = new int[]{1, 2, 3, 4};
        Arrays.parallelPrefix(pref, Integer::sum);
        Checks.assertEquals(Arrays.toString(pref), "[1, 3, 6, 10]", "parallelPrefix");

        int[] gen = new int[4];
        Arrays.setAll(gen, i -> i * i);
        Checks.assertEquals(Arrays.toString(gen), "[0, 1, 4, 9]", "setAll");

        Object[] deep1 = new Object[]{"a", new int[]{1, 2}};
        Object[] deep2 = new Object[]{"a", new int[]{1, 2}};
        Checks.assertTrue(Arrays.deepEquals(deep1, deep2), "deepEquals");
        Checks.assertEquals(Arrays.deepHashCode(deep1), Arrays.deepHashCode(deep2), "deepHashCode");

        List<String> words = new ArrayList<String>(Arrays.asList("bb", null, "a", "cc", "b"));
        words.sort(Comparator.nullsFirst(Comparator.comparingInt(String::length).thenComparing(Comparator.naturalOrder())));
        Checks.assertEquals(words.toString(), "[null, a, b, bb, cc]", "Comparator chaining + nullsFirst");

        System.out.println("API.UTIL.ARRAYS_AND_COMPARATOR passed");
    }
}
