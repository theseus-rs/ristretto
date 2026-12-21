public class Test {
    static {
        System.loadLibrary("jni_ctor_alloc");
    }

    public static class Pair {
        public final int a;
        public final long b;

        public Pair(int a, long b) {
            this.a = a + 1;
            this.b = b * 2L;
        }
    }

    public static class Grand {
        public int tag() { return 1; }
    }

    public static class Parent extends Grand {
        @Override
        public int tag() { return 2; }
    }

    public static class Leaf extends Parent {
        @Override
        public int tag() { return 3; }
    }

    private static native Pair createViaNewObject(Class<Pair> cls, int a, long b);
    private static native Pair createViaNewObjectV(Class<Pair> cls, int a, long b);
    private static native Pair createViaNewObjectA(Class<Pair> cls, int a, long b);
    private static native Pair createViaAllocAndInit(Class<Pair> cls, int a, long b);
    private static native int callNonvirtualChain(Leaf leaf, Class<Grand> g, Class<Parent> p, Class<Leaf> l);

    public static void main(String[] args) {
        Pair p1 = createViaNewObject(Pair.class, 10, 100L);
        Pair p2 = createViaNewObjectV(Pair.class, 20, 200L);
        Pair p3 = createViaNewObjectA(Pair.class, 30, 300L);
        Pair p4 = createViaAllocAndInit(Pair.class, 40, 400L);
        System.out.println("P1:" + p1.a + "," + p1.b + " P2:" + p2.a + "," + p2.b);
        System.out.println("P3:" + p3.a + "," + p3.b + " P4:" + p4.a + "," + p4.b);
        System.out.println("NONVIRT:" + callNonvirtualChain(new Leaf(), Grand.class, Parent.class, Leaf.class));
    }
}
