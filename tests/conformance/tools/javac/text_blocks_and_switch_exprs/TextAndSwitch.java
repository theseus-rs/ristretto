public class TextAndSwitch {
    public static String render(int code) {
        var header = """
                line1
                line2\s
                """;
        var label = switch (code) {
            case 1, 2 -> "low";
            case 3 -> {
                yield "mid";
            }
            default -> "high";
        };
        return header + label;
    }
}
