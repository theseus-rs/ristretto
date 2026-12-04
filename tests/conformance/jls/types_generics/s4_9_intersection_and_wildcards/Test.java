import java.util.*;
import support.Checks;

public class Test {
    interface Named { String name(); }
    interface Scored { int score(); }
    static class Item implements Named, Scored, Comparable<Item> {
        final String n;
        final int s;
        Item(String n, int s) { this.n = n; this.s = s; }
        public String name() { return n; }
        public int score() { return s; }
        public int compareTo(Item o) { return Integer.compare(this.s, o.s); }
    }

    static <T extends Named & Scored & Comparable<T>> String describeBest(List<T> items) {
        T best = items.get(0);
        for (T item : items) {
            if (item.compareTo(best) > 0) best = item;
        }
        return best.name() + ":" + best.score();
    }

    static void swapFirstLast(List<?> list) {
        swapHelper(list);
    }

    static <T> void swapHelper(List<T> list) {
        T tmp = list.get(0);
        list.set(0, list.get(list.size() - 1));
        list.set(list.size() - 1, tmp);
    }

    @SuppressWarnings({"unchecked", "rawtypes"})
    static void testHeapPollution() {
        List<String> strings = new ArrayList<String>();
        List raw = strings;
        raw.add(Integer.valueOf(123));
        Checks.assertThrows(ClassCastException.class, () -> {
            String s = strings.get(0);
            if (s == null) throw new AssertionError();
        }, "erased cast on polluted generic list must throw ClassCastException");
    }

    public static void main(String[] args) {
        List<Item> items = Arrays.asList(new Item("a", 10), new Item("b", 50), new Item("c", 30));
        Checks.assertEquals(describeBest(items), "b:50", "intersection bound best");

        List<String> words = new ArrayList<String>(Arrays.asList("first", "mid", "last"));
        swapFirstLast(words);
        Checks.assertEquals(words.toString(), "[last, mid, first]", "wildcard capture swap");

        testHeapPollution();
        System.out.println("JLS.4.9.INTERSECTION_AND_WILDCARDS passed");
    }
}
