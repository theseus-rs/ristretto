import java.util.function.BiFunction;

public class Test {
    record Triple(int a, String b, boolean c) {}

    static class Res implements AutoCloseable {
        static int closed = 0;
        @Override public void close() { closed++; }
    }

    public static void main(String[] args) {
        int _ = 1;
        String _ = "ignored";
        int count = 0;
        for (int _ : new int[] { 10, 20, 30 }) {
            count++;
        }
        try (var _ = new Res()) {
            Integer.parseInt("not-an-int");
        } catch (NumberFormatException _) {
            count += 10;
        }
        BiFunction<String, Integer, String> keepFirst = (s, _) -> s + "!";
        Object obj = new Triple(7, "mid", true);
        int extracted = switch (obj) {
            case Triple(int a, _, _) -> a;
            default -> -1;
        };
        System.out.println("count=" + count + " closed=" + Res.closed + " fn=" + keepFirst.apply("ok", 9) + " ext=" + extracted);
    }
}
