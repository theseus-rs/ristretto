public class Test {
    static int len(Object o) {
        if (o instanceof String s && s.length() > 0) return s.length();
        return -1;
    }
    public static void main(String[] args) {
        if (len("abc") != 3 || len("") != -1 || len(null) != -1 || len(123) != -1) throw new AssertionError("pattern instanceof");
        System.out.println("JLS.14.30.PATTERN_INSTANCEOF passed");
    }
}
