public class Test {
    static int step = 0;
    static String next(String tag) { return tag + (++step); }
    public static void main(String[] args) {
        Object nil = null;
        String s = next("a") + "-" + nil + "-" + 42 + "-" + true + "-" + next("b");
        if (!"a1-null-42-true-b2".equals(s)) throw new AssertionError("concat: " + s);
        System.out.println("JLS.15.18.STRING_CONCAT passed");
    }
}
