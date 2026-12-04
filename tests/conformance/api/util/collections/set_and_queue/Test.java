import java.util.*;
import support.Checks;

public class Test {
    enum Flag { A, B, C, D }

    public static void main(String[] args) {
        LinkedHashSet<String> lhs = new LinkedHashSet<String>(Arrays.asList("c", "a", "b", "a"));
        Checks.assertEquals(lhs.toString(), "[c, a, b]", "LinkedHashSet order & dedup");

        TreeSet<Integer> ts = new TreeSet<Integer>(Arrays.asList(5, 1, 9, 3));
        Checks.assertEquals(ts.pollFirst().intValue(), 1, "pollFirst");
        Checks.assertEquals(ts.pollLast().intValue(), 9, "pollLast");
        Checks.assertEquals(ts.toString(), "[3, 5]", "remaining TreeSet");

        EnumSet<Flag> es = EnumSet.range(Flag.B, Flag.C);
        Checks.assertEquals(es.toString(), "[B, C]", "EnumSet.range");
        Checks.assertEquals(EnumSet.complementOf(es).toString(), "[A, D]", "EnumSet.complementOf");

        ArrayDeque<String> dq = new ArrayDeque<String>();
        dq.addFirst("b");
        dq.addFirst("a");
        dq.addLast("c");
        Checks.assertEquals(dq.peekFirst(), "a", "peekFirst");
        Checks.assertEquals(dq.peekLast(), "c", "peekLast");
        Checks.assertEquals(dq.removeFirst(), "a", "removeFirst");
        Checks.assertThrows(NullPointerException.class, () -> dq.addLast(null), "ArrayDeque rejects null");

        PriorityQueue<Integer> pq = new PriorityQueue<Integer>(Collections.reverseOrder());
        pq.addAll(Arrays.asList(4, 1, 7, 3));
        Checks.assertEquals(pq.poll().intValue(), 7, "max-heap 1");
        Checks.assertEquals(pq.poll().intValue(), 4, "max-heap 2");
        Checks.assertEquals(pq.poll().intValue(), 3, "max-heap 3");
        Checks.assertEquals(pq.poll().intValue(), 1, "max-heap 4");

        System.out.println("API.UTIL.SET_AND_QUEUE passed");
    }
}
