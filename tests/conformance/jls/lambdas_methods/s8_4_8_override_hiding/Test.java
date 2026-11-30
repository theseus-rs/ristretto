public class Test {
    static class Base { int f = 1; static int s() { return 10; } int v() { return 100; } }
    static class Sub extends Base { int f = 2; static int s() { return 20; } @Override int v() { return 200; } }
    public static void main(String[] args) {
        Base ref = new Sub();
        if (ref.f != 1 || ref.s() != 10 || ref.v() != 200) throw new AssertionError("override vs hiding");
        System.out.println("JLS.8.4.8.OVERRIDE_HIDING passed");
    }
}
