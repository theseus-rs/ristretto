public class Test {
    sealed interface Node permits Leaf, Pair {}
    record Leaf<T>(T value) implements Node {}
    record Pair(Node left, Node right) implements Node {}

    static String describe(Object obj) {
        return switch (obj) {
            case null -> "null";
            case Leaf(Integer i) when i > 10 -> "big:" + i;
            case Leaf(Integer i) -> {
                String s = "small:" + i;
                yield s;
            }
            case Leaf(String s) -> "str:" + s;
            case Pair(Leaf(var a), Leaf(var b)) -> "pair:" + a + "+" + b;
            default -> "other";
        };
    }

    public static void main(String[] args) {
        System.out.println(describe(null));
        System.out.println(describe(new Leaf<>(42)));
        System.out.println(describe(new Leaf<>(3)));
        System.out.println(describe(new Leaf<>("hi")));
        System.out.println(describe(new Pair(new Leaf<>(1), new Leaf<>(2))));
    }
}
