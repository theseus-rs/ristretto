import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        List<String> list = new ArrayList<String>(Arrays.asList("d", "a", "c", "b"));
        list.sort(String::compareTo);
        Checks.assertEquals(list.toString(), "[a, b, c, d]", "sort");
        list.replaceAll(String::toUpperCase);
        Checks.assertEquals(list.toString(), "[A, B, C, D]", "replaceAll");

        // subList live view mutations
        List<String> sub = list.subList(1, 3);
        sub.set(0, "BB");
        sub.add("X");
        Checks.assertEquals(list.toString(), "[A, BB, C, X, D]", "subList reflected in backing list");
        sub.clear();
        Checks.assertEquals(list.toString(), "[A, D]", "subList.clear removes range");

        // ListIterator bidirectional navigation & mutation
        LinkedList<Integer> ll = new LinkedList<Integer>(Arrays.asList(1, 2, 3));
        ListIterator<Integer> it = ll.listIterator();
        Checks.assertEquals(it.next().intValue(), 1, "next 1");
        it.set(10);
        it.add(15);
        Checks.assertEquals(it.previous().intValue(), 15, "previous returns newly added");
        ll.removeIf(v -> v > 12);
        Checks.assertEquals(ll.toString(), "[10, 2, 3]", "removeIf");

        // Fail-fast ConcurrentModificationException
        Iterator<Integer> ff = ll.iterator();
        ll.add(99);
        Checks.assertThrows(ConcurrentModificationException.class, ff::next, "fail-fast CME");

        System.out.println("API.UTIL.LIST_IMPLEMENTATIONS passed");
    }
}
