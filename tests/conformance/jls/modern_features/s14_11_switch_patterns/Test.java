public class Test {
    sealed interface Expr permits Lit, Add {}
    record Lit(int v) implements Expr {}
    record Add(Expr a, Expr b) implements Expr {}
    static int eval(Expr e) {
        return switch (e) {
            case Lit(int v) when v < 0 -> -v;
            case Lit(int v) -> v;
            case Add(Expr a, Expr b) -> eval(a) + eval(b);
        };
    }
    static String describe(Object o) {
        return switch (o) {
            case null -> "null";
            case String s when s.isEmpty() -> "empty";
            case String s -> "str:" + s;
            default -> "other";
        };
    }
    public static void main(String[] args) {
        if (eval(new Add(new Lit(-3), new Lit(4))) != 7) throw new AssertionError("sealed switch");
        if (!"null".equals(describe(null)) || !"empty".equals(describe("")) || !"str:x".equals(describe("x"))) {
            throw new AssertionError("guarded switch");
        }
        System.out.println("JLS.14.11.SWITCH_PATTERNS passed");
    }
}
