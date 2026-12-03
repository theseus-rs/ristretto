import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        List<String> list = List.of("a", "b", "c");
        Checks.assertEquals(list.size(), 3, "List.of size");
        Checks.assertThrows(UnsupportedOperationException.class, () -> list.add("d"), "List.of immutable");
        Checks.assertThrows(NullPointerException.class, () -> List.of("a", null), "List.of null rejected");

        Set<Integer> set = Set.of(1, 2, 3);
        Checks.assertEquals(set.size(), 3, "Set.of size");
        Checks.assertThrows(IllegalArgumentException.class, () -> Set.of(1, 1), "Set.of duplicate rejected");
        Checks.assertThrows(UnsupportedOperationException.class, () -> set.remove(1), "Set.of immutable");

        Map<String, Integer> map = Map.of("x", 1, "y", 2);
        Checks.assertEquals(map.get("y").intValue(), 2, "Map.of");
        Checks.assertThrows(IllegalArgumentException.class, () -> Map.of("x", 1, "x", 2), "Map.of duplicate key");
        Checks.assertThrows(NullPointerException.class, () -> Map.of("x", null), "Map.of null value");

        List<String> copy = List.copyOf(new ArrayList<>(list));
        Checks.assertEquals(copy, list, "List.copyOf");
        Checks.assertThrows(UnsupportedOperationException.class, copy::clear, "copyOf immutable");

        // Arrays.mismatch & compareUnsigned (JDK 9/11+)
        Checks.assertEquals(Arrays.mismatch(new int[]{1, 2, 3}, new int[]{1, 2, 9}), 2, "Arrays.mismatch");
        Checks.assertEquals(Arrays.mismatch(new int[]{1, 2}, new int[]{1, 2}), -1, "Arrays.mismatch equal");
        Checks.assertTrue(Arrays.compareUnsigned(new byte[]{(byte) 0xFF}, new byte[]{0x01}) > 0, "compareUnsigned byte");

        System.out.println("API.UTIL.IMMUTABLE_FACTORIES passed");
    }
}
