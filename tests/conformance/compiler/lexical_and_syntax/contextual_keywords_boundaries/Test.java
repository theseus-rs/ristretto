public class Test {
    static int var(int record) {
        int yield = record + 1;
        int sealed = yield + 2;
        int permits = sealed + 3;
        int when = permits + 4;
        int module = when + 5;
        int exports = module + 6;
        int opens = exports + 7;
        int provides = opens + 8;
        int uses = provides + 9;
        return uses;
    }

    static String yield(String when) {
        return "yield:" + when;
    }

    public static void main(String[] args) {
        var x = var(10);
        String y = Test.yield("now");
        int sw = switch (x) {
            case 55 -> {
                String yield = "local";
                yield yield.length() + x;
            }
            default -> -1;
        };
        System.out.println("x=" + x + " y=" + y + " sw=" + sw);
    }
}
