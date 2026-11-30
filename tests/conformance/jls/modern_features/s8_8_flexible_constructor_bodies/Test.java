public class Test {
    static class Base {
        final int v;
        Base(int v) { this.v = v; check(); }
        void check() {}
    }
    static class Sub extends Base {
        final int extra;
        Sub(int v, int extra) {
            if (extra < 0) throw new IllegalArgumentException("neg");
            this.extra = extra;
            super(v);
        }
        @Override void check() {
            if (extra != 7) throw new AssertionError("prologue field not initialized before super(): " + extra);
        }
    }
    public static void main(String[] args) {
        Sub s = new Sub(10, 7);
        if (s.v != 10 || s.extra != 7) throw new AssertionError();
        try { new Sub(1, -1); throw new AssertionError("expected IAE"); } catch (IllegalArgumentException expected) {}
        System.out.println("JLS.8.8.FLEXIBLE_CONSTRUCTOR_BODIES passed");
    }
}
