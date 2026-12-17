public class LocalTypes {
    public static String describe(int x) {
        record Value(int n) {}
        class Helper {
            int offset() {
                return x + 1;
            }
        }
        Object obj = new Value(new Helper().offset());
        if (obj instanceof Value v && v.n() > 0) {
            return switch (obj) {
                case Value(var n) -> "val=" + n + ":" + Value.class.getSimpleName();
                default -> "other";
            };
        }
        return "none";
    }
}
