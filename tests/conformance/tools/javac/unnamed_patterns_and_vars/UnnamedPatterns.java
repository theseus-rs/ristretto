public class UnnamedPatterns {
    record Pair(String first, int second) {}

    public static int count(Object[] items) {
        int total = 0;
        for (var _ : items) {
            total++;
        }
        if (items.length > 0 && items[0] instanceof Pair(_, int y)) {
            total += y;
        }
        try {
            Integer.parseInt("bad");
        } catch (NumberFormatException _) {
            total += 1;
        }
        return total;
    }
}
