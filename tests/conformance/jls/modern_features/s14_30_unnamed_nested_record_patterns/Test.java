import java.util.ArrayList;
import java.util.List;
import java.util.function.BiFunction;

public class Test {
    record Pair<A, B>(A first, B second) {}
    record Triple<A, B, C>(A a, B b, C c) {}

    sealed interface Tree permits Leaf, Node {}
    record Leaf(int weight) implements Tree {}
    record Node(String label, Tree left, Tree right) implements Tree {}

    static final class TrackedResource implements AutoCloseable {
        final String name;
        final List<String> log;
        TrackedResource(String name, List<String> log) {
            this.name = name;
            this.log = log;
            log.add("open:" + name);
        }
        @Override
        public void close() {
            log.add("close:" + name);
        }
    }

    static String classifyTree(Tree t) {
        return switch (t) {
            case null -> "NULL";
            case Node(_, Leaf(int w), _) when w > 10 -> "HEAVY_LEFT:" + w;
            case Node(var name, _, Leaf(_)) -> "RIGHT_LEAF:" + name;
            case Node(_, _, _) -> "INTERNAL";
            case Leaf(_) -> "LEAF";
        };
    }

    public static void main(String[] args) {
        // 1. Deeply nested unnamed patterns in instanceof
        Object obj = new Triple<>("ignored-a", new Pair<>(42, "ignored-b"), 99.5);
        if (obj instanceof Triple(_, Pair(Integer x, _), _)) {
            System.out.println("TRIPLE_X:" + x);
        }
        Object nullMid = new Triple<>("a", null, "c");
        System.out.println("NULL_MID_MATCH:" + (nullMid instanceof Triple(_, Pair(_, _), _)));

        // 2. Guarded switch with unnamed patterns
        System.out.println("T1:" + classifyTree(new Node("n1", new Leaf(25), new Leaf(1))));
        System.out.println("T2:" + classifyTree(new Node("n2", new Leaf(5), new Leaf(1))));
        System.out.println("T3:" + classifyTree(new Node("n3", new Node("c", new Leaf(1), new Leaf(2)), new Node("d", new Leaf(1), new Leaf(2)))));
        System.out.println("T4:" + classifyTree(new Leaf(7)));
        System.out.println("T5:" + classifyTree(null));

        // 3. Unnamed variables in try-with-resources, enhanced-for, and lambdas preserving exact side-effect order
        List<String> log = new ArrayList<>();
        try (var _ = new TrackedResource("r1", log);
             var _ = new TrackedResource("r2", log)) {
            int count = 0;
            for (String _ : List.of("a", "b", "c")) {
                count++;
            }
            final int total = count;
            BiFunction<String, Integer, String> fn = (_, _) -> "const:" + total;
            log.add(fn.apply("x", 1));
        }
        System.out.println("SIDE_EFFECTS:" + log);
    }
}
