public class Test {
    static String f(int a) { return "prim"; }
    static String f(Integer a) { return "box"; }
    static String f(int... a) { return "var:" + (a == null ? -1 : a.length); }
    public static void main(String[] args) {
        if (!"prim".equals(f(1)) || !"box".equals(f(Integer.valueOf(1))) || !"var:0".equals(f())
                || !"var:2".equals(f(1, 2)) || !"var:-1".equals(f((int[]) null))) {
            throw new AssertionError("varargs overload");
        }
        System.out.println("JLS.15.12.VARARGS_OVERLOAD passed");
    }
}
