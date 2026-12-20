public class Test {
    record Pair<A, B>(A first, B second) {
        Pair {
            if (first == null) {
                throw new IllegalArgumentException("first");
            }
        }
        Pair(A single) {
            this(single, null);
        }
    }

    public static void main(String[] args) {
        record Local(int x, String name) {
            Local {
                name = name.trim();
            }
        }
        Pair<String, Integer> p1 = new Pair<>("k", 42);
        Pair<String, Integer> p2 = new Pair<>("k", 42);
        Pair<String, Integer> p3 = new Pair<>("only");
        Local loc = new Local(7, "  ok  ");
        System.out.println("eq=" + p1.equals(p2) + " hashEq=" + (p1.hashCode() == p2.hashCode()));
        System.out.println("p1=" + p1 + " p3=" + p3);
        System.out.println("loc=" + loc + " comps=" + Pair.class.getRecordComponents().length);
    }
}
