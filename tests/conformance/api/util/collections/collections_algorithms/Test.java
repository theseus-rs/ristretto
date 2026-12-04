import java.util.*;
import support.Checks;

public class Test {
    @SuppressWarnings({"unchecked", "rawtypes"})
    public static void main(String[] args) {
        List<Integer> nums = new ArrayList<Integer>(Arrays.asList(5, 2, 8, 2, 1));
        Collections.sort(nums);
        Checks.assertEquals(nums.toString(), "[1, 2, 2, 5, 8]", "sort");
        Checks.assertEquals(Collections.binarySearch(nums, 5), 3, "binarySearch");
        Checks.assertEquals(Collections.frequency(nums, 2), 2, "frequency");
        Collections.reverse(nums);
        Checks.assertEquals(nums.toString(), "[8, 5, 2, 2, 1]", "reverse");
        Collections.rotate(nums, 2);
        Checks.assertEquals(nums.toString(), "[2, 1, 8, 5, 2]", "rotate");
        Checks.assertTrue(Collections.disjoint(Arrays.asList(1, 2), Arrays.asList(3, 4)), "disjoint true");
        Checks.assertFalse(Collections.disjoint(Arrays.asList(1, 2), Arrays.asList(2, 3)), "disjoint false");
        Checks.assertEquals(Collections.nCopies(3, "x").toString(), "[x, x, x]", "nCopies");

        List<String> unmod = Collections.unmodifiableList(new ArrayList<String>(Arrays.asList("a")));
        Checks.assertThrows(UnsupportedOperationException.class, () -> unmod.add("b"), "unmodifiable throws UOE");

        List<String> checked = Collections.checkedList(new ArrayList<String>(), String.class);
        List raw = checked;
        Checks.assertThrows(ClassCastException.class, () -> raw.add(Integer.valueOf(1)), "checkedList throws CCE");

        Checks.assertEquals(Collections.singletonList("only").size(), 1, "singletonList");
        Checks.assertEquals(Collections.emptyMap().size(), 0, "emptyMap");

        System.out.println("API.UTIL.COLLECTIONS_ALGORITHMS passed");
    }
}
