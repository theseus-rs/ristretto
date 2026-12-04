import java.util.*;
import support.Checks;

public class Test {
    // Colliding key to force HashMap treeification (> TREEIFY_THRESHOLD = 8)
    static final class Collide implements Comparable<Collide> {
        final int id;
        Collide(int id) { this.id = id; }
        @Override public int hashCode() { return 42; }
        @Override public boolean equals(Object o) { return (o instanceof Collide) && ((Collide) o).id == id; }
        @Override public int compareTo(Collide o) { return Integer.compare(this.id, o.id); }
    }

    public static void main(String[] args) {
        // HashMap treeification & untreeification under heavy collisions
        HashMap<Collide, Integer> hm = new HashMap<Collide, Integer>(64);
        for (int i = 0; i < 30; i++) {
            hm.put(new Collide(i), i * 10);
        }
        Checks.assertEquals(hm.size(), 30, "treeified HashMap size");
        for (int i = 0; i < 30; i++) {
            Checks.assertEquals(hm.get(new Collide(i)).intValue(), i * 10, "treeified lookup " + i);
        }
        for (int i = 0; i < 25; i++) {
            hm.remove(new Collide(i));
        }
        Checks.assertEquals(hm.size(), 5, "untreeified size");
        Checks.assertEquals(hm.get(new Collide(29)).intValue(), 290, "post-untreeify lookup");

        // Map default methods: compute, computeIfAbsent, merge, putIfAbsent, replaceAll
        Map<String, Integer> m = new HashMap<String, Integer>();
        m.putIfAbsent("a", 1);
        m.putIfAbsent("a", 99);
        Checks.assertEquals(m.get("a").intValue(), 1, "putIfAbsent");
        m.merge("a", 5, Integer::sum);
        m.merge("b", 7, Integer::sum);
        m.computeIfAbsent("c", k -> k.length() * 10);
        m.compute("b", (k, v) -> v == null ? 0 : v * 2);
        Checks.assertEquals(m.get("a").intValue(), 6, "merge existing");
        Checks.assertEquals(m.get("b").intValue(), 14, "compute");
        Checks.assertEquals(m.get("c").intValue(), 10, "computeIfAbsent");

        // LinkedHashMap LRU accessOrder + removeEldestEntry
        LinkedHashMap<String, Integer> lru = new LinkedHashMap<String, Integer>(16, 0.75f, true) {
            @Override protected boolean removeEldestEntry(Map.Entry<String, Integer> eldest) { return size() > 2; }
        };
        lru.put("k1", 1);
        lru.put("k2", 2);
        lru.get("k1"); // k1 is now MRU, k2 is LRU
        lru.put("k3", 3); // evicts k2
        Checks.assertEquals(lru.keySet().toString(), "[k1, k3]", "LRU eviction order");

        // TreeMap NavigableMap
        TreeMap<Integer, String> tm = new TreeMap<Integer, String>();
        tm.put(10, "ten"); tm.put(20, "twenty"); tm.put(30, "thirty");
        Checks.assertEquals(tm.floorKey(25).intValue(), 20, "floorKey");
        Checks.assertEquals(tm.ceilingKey(25).intValue(), 30, "ceilingKey");
        Checks.assertEquals(tm.lowerKey(20).intValue(), 10, "lowerKey");
        Checks.assertEquals(tm.higherKey(20).intValue(), 30, "higherKey");
        Checks.assertEquals(tm.descendingKeySet().toString(), "[30, 20, 10]", "descendingKeySet");
        Checks.assertEquals(tm.subMap(10, false, 30, true).keySet().toString(), "[20, 30]", "subMap bounds");

        System.out.println("API.UTIL.MAP_HASH_TREE_LINKED passed");
    }
}
