public class Test {
    static String pick(Object o) { return "Object"; }
    static String pick(CharSequence c) { return "CharSequence"; }
    static String pick(String s) { return "String"; }
    public static void main(String[] args) {
        CharSequence cs = "hi";
        if (!"String".equals(pick("hi")) || !"CharSequence".equals(pick(cs)) || !"String".equals(pick(null))) {
            throw new AssertionError("most specific overload");
        }
        System.out.println("JLS.15.12.OVERLOAD_MOST_SPECIFIC passed");
    }
}
