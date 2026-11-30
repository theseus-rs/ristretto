public class Test {
    static int fail() { throw new IllegalStateException("first"); }
    static int second(StringBuilder sb) { sb.append("2"); return 2; }
    public static void main(String[] args) {
        int i = 1;
        int res = i + (i = 2) + i; // 1 + 2 + 2 = 5
        if (res != 5) throw new AssertionError("res=" + res);
        StringBuilder sb = new StringBuilder();
        try {
            int x = fail() + second(sb);
            throw new AssertionError("got " + x);
        } catch (IllegalStateException expected) {
            if (sb.length() != 0) throw new AssertionError("RHS evaluated after LHS threw");
        }
        System.out.println("JLS.15.7.EVAL_ORDER passed");
    }
}
