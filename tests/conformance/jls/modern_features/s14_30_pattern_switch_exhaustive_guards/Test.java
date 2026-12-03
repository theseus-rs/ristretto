import support.Checks;

public class Test {
    sealed interface Shape permits Circle, Rect {}
    record Circle(double r) implements Shape {}
    record Rect(double w, double h) implements Shape {}
    record Box<T>(T value) {}
    record ThrowingRec(int x) {
        @Override
        public int x() {
            if (x < 0) throw new IllegalStateException("bad-x");
            return x;
        }
    }

    static String classify(Object obj, StringBuilder guardLog) {
        return switch (obj) {
            case null -> "null";
            case Circle(double r) when log(guardLog, "big") && r > 10.0 -> "big-circle";
            case Circle(double r) when log(guardLog, "small") && r > 0.0 -> "small-circle";
            case Circle(double r) -> "zero-circle";
            case Rect(double w, double h) when w == h -> "square:" + (int) w;
            case Rect(double w, double h) -> "rect:" + (int) (w * h);
            case Box(String s) -> "box-str:" + s;
            case Box(Integer i) -> "box-int:" + i;
            default -> "other";
        };
    }

    static boolean log(StringBuilder sb, String tag) {
        sb.append(tag).append(',');
        return true;
    }

    static int deconstructThrowing(Object obj) {
        return switch (obj) {
            case ThrowingRec(int x) -> x;
            default -> -1;
        };
    }

    public static void main(String[] args) {
        StringBuilder gl = new StringBuilder();
        Checks.assertEquals(classify(null, gl), "null", "case null");
        Checks.assertEquals(classify(new Circle(5.0), gl), "small-circle", "guarded fallthrough");
        Checks.assertEquals(gl.toString(), "big,small,", "guard eval order");

        Checks.assertEquals(classify(new Rect(4, 4), gl), "square:4", "square guard");
        Checks.assertEquals(classify(new Rect(3, 5), gl), "rect:15", "rect");
        Checks.assertEquals(classify(new Box<>("ok"), gl), "box-str:ok", "generic record pattern String");
        Checks.assertEquals(classify(new Box<>(9), gl), "box-int:9", "generic record pattern Integer");

        // Record accessor throwing during pattern deconstruction must wrap in MatchException!
        Checks.assertEquals(deconstructThrowing(new ThrowingRec(12)), 12, "normal deconstruct");
        MatchException me = Checks.assertThrows(MatchException.class,
            () -> deconstructThrowing(new ThrowingRec(-1)),
            "throwing accessor wraps in MatchException");
        Checks.assertTrue(me.getCause() instanceof IllegalStateException, "MatchException cause");

        System.out.println("JLS.14.30.PATTERN_SWITCH_EXHAUSTIVE_GUARDS passed");
    }
}
