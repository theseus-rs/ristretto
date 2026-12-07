import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Set;

public class Test {
    public static void main(String[] args) {
        Set<String> s = Set.of("a", "b", "c", "d", "e", "f");
        Map<String, Integer> m = Map.of("k1", 1, "k2", 2, "k3", 3, "k4", 4);
        if (s.size() != 6 || !s.contains("c") || m.size() != 4 || m.get("k3") != 3) {
            throw new AssertionError("content mismatch");
        }
        try {
            s.add("z");
            throw new AssertionError("expected UOE on Set.of.add");
        } catch (UnsupportedOperationException expected) {}
        try {
            Set.of("dup", "dup");
            throw new AssertionError("expected IAE on duplicate Set.of");
        } catch (IllegalArgumentException expected) {}
        try {
            Map.of("k", null);
            throw new AssertionError("expected NPE on null Map.of value");
        } catch (NullPointerException expected) {}
        try {
            List.of("ok", null);
            throw new AssertionError("expected NPE on null List.of element");
        } catch (NullPointerException expected) {}

        // Verify immutable Set iteration returns exact elements without duplicates.
        List<String> iterated = new ArrayList<>(s);
        if (iterated.size() != 6 || !iterated.containsAll(s)) {
            throw new AssertionError("iteration mismatch");
        }
        System.out.println("IMMUTABLE_OK");
    }
}
