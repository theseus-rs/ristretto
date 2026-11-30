public class Test {
    record Pair<A, B>(A first, B second) {}
    record Wrap(Pair<String, Integer> inner) {}
    public static void main(String[] args) {
        Object o = new Wrap(new Pair<>("ok", 21));
        if (!(o instanceof Wrap(Pair(String s, Integer n))) || !"ok".equals(s) || n != 21) {
            throw new AssertionError("record pattern");
        }
        System.out.println("JLS.14.30.RECORD_PATTERNS passed");
    }
}
