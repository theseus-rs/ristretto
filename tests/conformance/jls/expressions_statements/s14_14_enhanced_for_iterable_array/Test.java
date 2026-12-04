import java.util.Arrays;
import java.util.List;
import support.Checks;

public class Test {
    static int calls = 0;

    static int[] getArray() {
        calls++;
        return new int[]{2, 4, 6};
    }

    public static void main(String[] args) {
        int sum = 0;
        for (int v : getArray()) {
            sum += v;
        }
        Checks.assertEquals(calls, 1, "array expression evaluated once");
        Checks.assertEquals(sum, 12, "array sum");

        int[] nullArr = null;
        Checks.assertThrows(NullPointerException.class, () -> {
            int s = 0;
            for (int v : nullArr) { s += v; }
            if (s == 999) throw new AssertionError();
        }, "null array enhanced-for NPE");

        Iterable<String> nullIter = null;
        Checks.assertThrows(NullPointerException.class, () -> {
            for (String s : nullIter) { if (s == null) break; }
        }, "null Iterable enhanced-for NPE");

        List<Integer> withNull = Arrays.asList(1, null, 3);
        Checks.assertThrows(NullPointerException.class, () -> {
            int total = 0;
            for (int x : withNull) { total += x; }
            if (total == 999) throw new AssertionError();
        }, "unboxing null element throws NPE");

        System.out.println("JLS.14.14.ENHANCED_FOR_ITERABLE_ARRAY passed");
    }
}
