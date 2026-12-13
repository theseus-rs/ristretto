public class PatternSwitch {
    public record Pair(String label, int value) {}

    public static String format(Object input) {
        return switch (input) {
            case Pair(var label, var value) when value > 0 -> label + "=" + value;
            case Pair(var label, var ignored) -> label + "=nonpositive";
            case null, default -> "other";
        };
    }
}
