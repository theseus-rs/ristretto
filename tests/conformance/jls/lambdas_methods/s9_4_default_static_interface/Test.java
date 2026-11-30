public class Test {
    interface A { default String tag() { return "A"; } static int one() { return 1; } }
    interface B extends A { @Override default String tag() { return "B"; } }
    interface C { default String tag() { return "C"; } }
    static class Impl1 implements A, B {}
    static class Impl2 implements A, C { @Override public String tag() { return A.super.tag() + C.super.tag(); } }
    public static void main(String[] args) {
        if (!"B".equals(new Impl1().tag()) || !"AC".equals(new Impl2().tag()) || A.one() != 1) {
            throw new AssertionError("default/static interface");
        }
        System.out.println("JLS.9.4.DEFAULT_STATIC_INTERFACE passed");
    }
}
