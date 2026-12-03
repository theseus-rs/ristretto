import java.util.*;
import java.util.concurrent.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        ConcurrentSkipListMap<Integer, String> cslm = new ConcurrentSkipListMap<Integer, String>();
        cslm.put(3, "c"); cslm.put(1, "a"); cslm.put(2, "b");
        Checks.assertEquals(cslm.keySet().toString(), "[1, 2, 3]", "CSLM sorted");
        Checks.assertEquals(cslm.ceilingEntry(2).getValue(), "b", "CSLM ceilingEntry");

        ConcurrentSkipListSet<String> csls = new ConcurrentSkipListSet<String>(Arrays.asList("z", "a", "m"));
        Checks.assertEquals(csls.pollFirst(), "a", "CSLS pollFirst");
        Checks.assertEquals(csls.pollLast(), "z", "CSLS pollLast");

        ConcurrentLinkedDeque<Integer> cld = new ConcurrentLinkedDeque<Integer>();
        cld.addFirst(2); cld.addFirst(1); cld.addLast(3);
        Checks.assertEquals(cld.pollFirst().intValue(), 1, "CLD pollFirst");
        Checks.assertEquals(cld.pollLast().intValue(), 3, "CLD pollLast");

        CopyOnWriteArraySet<String> cow = new CopyOnWriteArraySet<String>(Arrays.asList("a", "b", "a"));
        Checks.assertEquals(cow.size(), 2, "COWAS dedup");
        Iterator<String> snap = cow.iterator();
        cow.add("c");
        Checks.assertEquals(snap.next(), "a", "COWAS snapshot iterator does not throw CME");

        // ConcurrentHashMap bulk operations (search, reduce, forEach)
        ConcurrentHashMap<String, Integer> chm = new ConcurrentHashMap<String, Integer>();
        for (int i = 1; i <= 20; i++) chm.put("k" + i, i);
        Integer sum = chm.reduceValues(1, Integer::sum);
        Checks.assertEquals(sum.intValue(), 210, "CHM reduceValues");
        String found = chm.search(1, (k, v) -> v == 15 ? k : null);
        Checks.assertEquals(found, "k15", "CHM search");

        System.out.println("API.CONCURRENT.CONCURRENT_COLLECTIONS passed");
    }
}
