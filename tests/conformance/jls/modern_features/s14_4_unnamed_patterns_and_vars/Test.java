import java.util.List;
import java.util.function.BiFunction;
import support.Checks;

public class Test {
    record Triple(String a, int b, double c) {}

    static int sideEffects = 0;

    static int bump() {
        return ++sideEffects;
    }

    static AutoCloseable resource(StringBuilder log, String tag) {
        log.append("open:").append(tag).append(';');
        return () -> log.append("close:").append(tag).append(';');
    }

    public static void main(String[] args) throws Exception {
        // Unnamed local variables evaluate initializers for side effects
        int _ = bump();
        int _ = bump();
        Checks.assertEquals(sideEffects, 2, "unnamed locals evaluate RHS");

        // Unnamed loop variable
        int count = 0;
        for (var _ : List.of("a", "b", "c")) {
            count++;
        }
        Checks.assertEquals(count, 3, "unnamed enhanced-for");

        // Unnamed catch variable
        boolean caught = false;
        try {
            Integer.parseInt("not-a-number");
        } catch (NumberFormatException _) {
            caught = true;
        }
        Checks.assertTrue(caught, "unnamed catch");

        // Unnamed try-with-resources variable
        StringBuilder log = new StringBuilder();
        try (var _ = resource(log, "R1")) {
            log.append("body;");
        }
        Checks.assertEquals(log.toString(), "open:R1;body;close:R1;", "unnamed TWR");

        // Unnamed lambda parameters
        BiFunction<String, Integer, String> fn = (_, _) -> "const";
        Checks.assertEquals(fn.apply("x", 1), "const", "unnamed lambda params");

        // Unnamed record pattern components
        Object obj = new Triple("hello", 42, 3.14);
        int extracted = switch (obj) {
            case Triple(_, int middle, _) -> middle;
            default -> -1;
        };
        Checks.assertEquals(extracted, 42, "unnamed record pattern components");

        System.out.println("JLS.14.4.UNNAMED_PATTERNS_AND_VARS passed");
    }
}
