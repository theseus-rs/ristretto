public class Test {
    // --- 1. CHA Virtual + Dynamic Subclass Invalidation ---
    static class Base {
        int compute(int x) {
            return x * 2 + 1;
        }
    }

    static class Sub extends Base {
        @Override
        int compute(int x) {
            return x * 3 + 7;
        }
    }

    public static long runChaVirtual(Base obj, int n) {
        long sum = 0;
        for (int i = 0; i < n; i++) {
            sum += obj.compute(i);
        }
        return sum;
    }

    public static long testChaVirtualPhase1() {
        Base b = new Base();
        return runChaVirtual(b, 200);
    }

    public static long testChaVirtualPhase2() {
        Base b = new Base();
        Sub s = new Sub();
        return runChaVirtual(b, 200) + runChaVirtual(s, 200);
    }

    // --- 2. CHA Interface + Dynamic Second Implementor ---
    interface Op {
        int apply(int x);
    }

    static class ImplA implements Op {
        @Override
        public int apply(int x) {
            return x + 5;
        }
    }

    static class ImplB implements Op {
        @Override
        public int apply(int x) {
            return x * 4 - 1;
        }
    }

    public static long runChaInterface(Op op, int n) {
        long sum = 0;
        for (int i = 0; i < n; i++) {
            sum += op.apply(i);
        }
        return sum;
    }

    public static long testChaInterfacePhase1() {
        Op a = new ImplA();
        return runChaInterface(a, 200);
    }

    public static long testChaInterfacePhase2() {
        Op a = new ImplA();
        Op b = new ImplB();
        return runChaInterface(a, 200) + runChaInterface(b, 200);
    }

    // --- 3. Tier-2 Bimorphic Speculative Inlining + 3rd-Class Guard Miss ---
    interface Poly {
        int step(int v);
    }

    static class PolyA implements Poly {
        @Override
        public int step(int v) {
            return v + 3;
        }
    }

    static class PolyB implements Poly {
        @Override
        public int step(int v) {
            return v * 2 - 1;
        }
    }

    static class PolyC implements Poly {
        @Override
        public int step(int v) {
            return v + 11;
        }
    }

    public static long runBimorphic(Poly[] items, int rounds) {
        long acc = 0;
        for (int r = 0; r < rounds; r++) {
            for (int i = 0; i < items.length; i++) {
                acc += items[i].step(r + i);
            }
        }
        return acc;
    }

    public static long testBimorphicAndGuardMiss() {
        Poly[] two = new Poly[] { new PolyA(), new PolyB(), new PolyA(), new PolyB() };
        long total = 0;
        for (int iter = 0; iter < 40; iter++) {
            total += runBimorphic(two, 20);
        }
        Poly[] three = new Poly[] { new PolyA(), new PolyB(), new PolyC() };
        total += runBimorphic(three, 20);
        return total;
    }

    // --- 4. Escape Analysis Lock Elision + Multi-Threaded Escaping Lock ---
    static class SyncCounter {
        private int count;

        synchronized int bump(int delta) {
            count += delta;
            return count;
        }

        synchronized int get() {
            return count;
        }
    }

    public static int runLockElision(int n) {
        SyncCounter local = new SyncCounter();
        int last = 0;
        for (int i = 1; i <= n; i++) {
            last = local.bump(i & 7);
        }
        return last;
    }

    public static int runEscapingLockContention() throws InterruptedException {
        final SyncCounter shared = new SyncCounter();
        Thread t1 = new Thread(() -> {
            for (int i = 0; i < 5000; i++) {
                shared.bump(1);
            }
        });
        Thread t2 = new Thread(() -> {
            for (int i = 0; i < 5000; i++) {
                shared.bump(1);
            }
        });
        t1.start();
        t2.start();
        t1.join();
        t2.join();
        return shared.get();
    }

    // --- 5. Escape Analysis Scalar Replacement + GC Root Preservation ---
    static final class Pair {
        int num;
        byte narrow;
        String label;

        Pair(int num, byte narrow, String label) {
            this.num = num;
            this.narrow = narrow;
            this.label = label;
        }
    }

    public static long runScalarReplacementWithGc(int n) {
        long sum = 0;
        for (int i = 0; i < n; i++) {
            String s = (i % 50 == 0) ? new String(new char[] { 'o', 'k', (char) ('0' + (i % 10)) }) : "hi";
            Pair p = new Pair(i * 3, (byte) (i + 100), s);
            if (i % 50 == 0) {
                System.gc();
            }
            if (p != null) {
                sum += p.num + p.narrow + p.label.length();
            }
        }
        return sum;
    }

    static final class Vec2 {
        final double x;
        final double y;

        Vec2(double x, double y) {
            this.x = x;
            this.y = y;
        }

        Vec2 plus(double dx, double dy) {
            return new Vec2(this.x + dx, this.y + dy);
        }
    }

    public static long runScalarReturnedFromHelper(int n) {
        double acc = 0.0;
        for (int i = 0; i < n; i++) {
            Vec2 a = new Vec2(i * 0.5, i * 0.25);
            Vec2 b = a.plus(1.5, 2.5);
            acc += b.x + b.y;
        }
        return Double.doubleToRawLongBits(acc);
    }

    // --- 6. Hot-Loop OSR inside <clinit> (non-eagerly JIT-compiled method!) ---
    static final class OsrHolder {
        static final long RESULT;
        static {
            long acc = 0;
            for (int i = 0; i < 20000; i++) {
                acc += (long) i * 3L - 1L;
            }
            RESULT = acc;
        }
    }

    public static long runClinitOsr() {
        return OsrHolder.RESULT;
    }

    // --- 7. Mid-Loop One-Way CHA Deoptimization Trap (with local-slot reuse across loops) ---
    static class DeoptBase {
        int val(int k) {
            return k + 10;
        }
    }

    static class DeoptSub extends DeoptBase {
        @Override
        int val(int k) {
            return k * 5 + 1;
        }
    }

    private static DeoptBase loadDeoptSub() {
        return new DeoptSub();
    }

    public static long runMidLoopChaDeopt() {
        DeoptBase cur = new DeoptBase();
        long sum = 0;
        for (int i = 0; i < 10; i++) {
            if (i == 5) {
                cur = loadDeoptSub();
            }
            // Repeated calls on the same receiver exercise per-receiver CHA elision + mid-loop
            // invalidation trapping directly via DEOPT_TRAP into the Stage-3 Register VM.
            int a = cur.val(i);
            int b = cur.val(i + 1);
            sum += a + b;
        }
        // Second loop reuses local variable slots with a different type (double).
        double dacc = 0.0;
        for (int j = 0; j < 4; j++) {
            dacc += cur.val(j);
        }
        return sum + (long) dacc;
    }

    // --- 8. Tail Self-Recursion Elimination (TCE) & StackOverflowError Preservation ---
    private static long sumTail(int n, long acc) {
        if (n <= 0) {
            return acc;
        }
        return sumTail(n - 1, acc + n);
    }

    public static long runDeepTailRecursion(int n) {
        return sumTail(n, 0L);
    }

    private static int infiniteTail(int n) {
        return infiniteTail(n + 1);
    }

    public static boolean runInfiniteTailOverflow() {
        try {
            infiniteTail(0);
            return false;
        } catch (StackOverflowError e) {
            return true;
        }
    }
}
