public class Test {
    static final class Immutable {
        final int a;
        final String b;
        Immutable(int a, String b) { this.a = a; this.b = b; }
    }
    static Immutable holder;
    public static void main(String[] args) throws Exception {
        for (int i = 1; i <= 100; i++) {
            holder = null;
            final int v = i;
            Thread pub = new Thread(new Runnable() {
                public void run() { holder = new Immutable(v, "v" + v); }
            });
            pub.start();
            Immutable h;
            while ((h = holder) == null) { Thread.yield(); }
            if (h.a != v || !("v" + v).equals(h.b)) throw new AssertionError("final field freeze violated");
            pub.join();
        }
        System.out.println("JLS.17.4.FINAL_FIELD_FREEZE passed");
    }
}
