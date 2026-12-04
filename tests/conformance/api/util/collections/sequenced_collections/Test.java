import java.util.*;
import support.Checks;

public class Test {
    public static void main(String[] args) {
        SequencedCollection<String> list = new ArrayList<>(List.of("b", "c"));
        list.addFirst("a");
        list.addLast("d");
        Checks.assertEquals(list.getFirst(), "a", "getFirst");
        Checks.assertEquals(list.getLast(), "d", "getLast");
        SequencedCollection<String> rev = list.reversed();
        Checks.assertEquals(rev.toString(), "[d, c, b, a]", "reversed view");
        rev.addFirst("z"); // live view appends to end of backing list!
        Checks.assertEquals(list.getLast(), "z", "reversed mutation reflected");
        Checks.assertEquals(list.removeFirst(), "a", "removeFirst");
        Checks.assertEquals(list.removeLast(), "z", "removeLast");

        SequencedSet<String> set = new LinkedHashSet<>(List.of("x", "y", "z"));
        set.addFirst("z"); // moves existing element to front!
        Checks.assertEquals(set.toString(), "[z, x, y]", "LinkedHashSet.addFirst repositions");

        SequencedMap<String, Integer> map = new LinkedHashMap<>();
        map.put("b", 2);
        map.putFirst("a", 1);
        map.putLast("c", 3);
        Checks.assertEquals(map.firstEntry().getKey(), "a", "firstEntry");
        Checks.assertEquals(map.lastEntry().getKey(), "c", "lastEntry");
        Checks.assertEquals(map.reversed().sequencedKeySet().toString(), "[c, b, a]", "reversed map keys");
        Checks.assertEquals(map.pollFirstEntry().getKey(), "a", "pollFirstEntry");
        Checks.assertEquals(map.pollLastEntry().getKey(), "c", "pollLastEntry");

        SequencedCollection<String> unmod = Collections.unmodifiableSequencedCollection(list);
        Checks.assertThrows(UnsupportedOperationException.class, () -> unmod.addFirst("q"), "unmodifiable sequenced");

        System.out.println("API.UTIL.SEQUENCED_COLLECTIONS passed");
    }
}
