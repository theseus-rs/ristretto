import java.util.ArrayList;
import java.util.List;

public class Test {
    record Box<T>(T value) {}
    record Pair<A, B>(A first, B second) {}

    sealed interface Expr permits Lit, Add, Bad {}
    record Lit(int n) implements Expr {}
    record Add(Expr left, Expr right) implements Expr {}
    record Bad(int code) implements Expr {
        @Override
        public int code() {
            throw new IllegalStateException("bad-accessor:" + code);
        }
    }

    enum Tier { LOW, MID, HIGH }

    static String evalGeneric(Object obj, List<String> log) {
        return switch (obj) {
            case null -> "NULL";
            case Pair(Box(Integer i), Box(String s)) when logGuard(log, "G1:" + i, i > 10) -> "BIG_INT:" + i + ":" + s;
            case Pair(Box(Integer i), Box(String s)) when logGuard(log, "G2:" + i, i > 0) -> "POS_INT:" + i + ":" + s;
            case Pair(Box(Number n), Box(var any)) -> "NUM_PAIR:" + n + ":" + any;
            case Pair(var a, var b) -> "RAW_PAIR:" + a + ":" + b;
            case Tier.HIGH -> "TIER_HIGH";
            case Tier t when logGuard(log, "T:" + t, t == Tier.MID) -> "TIER_MID";
            case Tier t -> "TIER_OTHER:" + t;
            default -> "DEFAULT:" + obj;
        };
    }

    static boolean logGuard(List<String> log, String tag, boolean result) {
        log.add(tag + "=" + result);
        return result;
    }

    static int evalExpr(Expr e) {
        return switch (e) {
            case Lit(int n) -> n;
            case Add(Lit(int a), Lit(int b)) -> a + b;
            case Add(Expr l, Expr r) -> evalExpr(l) + evalExpr(r);
            case Bad(int c) -> c;
        };
    }

    public static void main(String[] args) {
        List<String> log = new ArrayList<>();

        // 1. Multiple guarded arms on same nested record pattern + side-effect order
        System.out.println("R1:" + evalGeneric(new Pair<>(new Box<>(5), new Box<>("five")), log));
        System.out.println("R2:" + evalGeneric(new Pair<>(new Box<>(20), new Box<>("twenty")), log));
        // 2. Null nested component must NOT throw NPE; falls through to broader Pair(var a, var b)
        System.out.println("R3:" + evalGeneric(new Pair<>(null, new Box<>("x")), log));
        System.out.println("R4:" + evalGeneric(new Pair<>(new Box<>(3.5), new Box<>(null)), log));
        System.out.println("R5:" + evalGeneric(null, log));
        // 3. Qualified enum constants + guarded enum pattern
        System.out.println("R6:" + evalGeneric(Tier.HIGH, log) + "|" + evalGeneric(Tier.MID, log) + "|" + evalGeneric(Tier.LOW, log));
        System.out.println("LOG:" + log);

        // 4. Wildcard generic record pattern instanceof narrowing
        Box<? extends Number> numBox = new Box<>(42L);
        if (numBox instanceof Box(Long l)) {
            System.out.println("WILDCARD_LONG:" + l);
        }
        Box<Box<String>> nullInner = new Box<>(null);
        boolean matchedNullInner = nullInner instanceof Box(Box(String s));
        System.out.println("NULL_INNER_MATCH:" + matchedNullInner);

        // 5. Sealed recursive pattern switch + MatchException on throwing accessor
        System.out.println("EXPR:" + evalExpr(new Add(new Add(new Lit(3), new Lit(4)), new Lit(5))));
        try {
            evalExpr(new Bad(9));
            System.out.println("BAD:UNEXPECTED_OK");
        } catch (MatchException e) {
            System.out.println("BAD:ME:" + e.getCause().getClass().getSimpleName() + ":" + e.getCause().getMessage());
        }
    }
}
