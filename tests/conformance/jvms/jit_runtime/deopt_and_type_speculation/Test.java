/**
 * Verifies speculative JIT optimizations and deoptimization bailouts:
 * null-check speculation, checkcast/aastore speculation, conditional escape materialization,
 * and late bimorphic-to-megamorphic interface dispatch transitions.
 */
public class Test {
    static final class Box {
        int a;
        long b;

        Box(int a, long b) {
            this.a = a;
            this.b = b;
        }
    }

    interface Greeter {
        int score(int x);
    }

    static final class G1 implements Greeter {
        public int score(int x) { return x + 1; }
    }

    static final class G2 implements Greeter {
        public int score(int x) { return x * 2; }
    }

    static final class G3 implements Greeter {
        public int score(int x) { return x * 3 - 1; }
    }

    static final class G4 implements Greeter {
        public int score(int x) { return x ^ 0x55; }
    }

    private static volatile Box escapedBox;

    private static int nullCheckTarget(Box b, int delta) {
        int x = b.a + delta;
        return x * 3;
    }

    private static int castTarget(Object obj) {
        Box b = (Box) obj;
        return b.a + (int) b.b;
    }

    private static void arrayStoreTarget(Object[] arr, int idx, Object val) {
        arr[idx] = val;
    }

    private static long conditionalEscape(int i, boolean shouldEscape) {
        Box local = new Box(i, i * 11L + 3L);
        if (shouldEscape) {
            escapedBox = local;
        }
        return local.a + local.b;
    }

    private static int hotInterface(Greeter g, int x) {
        return g.score(x);
    }

    public static void main(String[] args) {
        Box sample = new Box(7, 13L);
        long nullSum = 0;
        int npeCount = 0;
        for (int i = 0; i < 12000; i++) {
            try {
                nullSum += nullCheckTarget(i == 11500 ? null : sample, i & 15);
            } catch (NullPointerException e) {
                npeCount++;
            }
        }

        long castSum = 0;
        int cceCount = 0;
        for (int i = 0; i < 12000; i++) {
            try {
                castSum += castTarget(i == 11600 ? "wrong-type" : sample);
            } catch (ClassCastException e) {
                cceCount++;
            }
        }

        String[] strArr = new String[4];
        int aseCount = 0;
        for (int i = 0; i < 12000; i++) {
            try {
                arrayStoreTarget(strArr, i & 3, i == 11700 ? Integer.valueOf(99) : "ok");
            } catch (ArrayStoreException e) {
                aseCount++;
            }
        }

        long eaSum = 0;
        for (int i = 0; i < 12000; i++) {
            eaSum += conditionalEscape(i, i == 11999);
        }
        Box mat = escapedBox;
        if (mat == null || mat.a != 11999 || mat.b != 11999 * 11L + 3L) {
            throw new AssertionError("conditional escape materialization failed");
        }

        // Warm up monomorphic -> bimorphic -> megamorphic interface call site.
        Greeter g1 = new G1();
        Greeter g2 = new G2();
        Greeter g3 = new G3();
        Greeter g4 = new G4();
        long ifaceSum = 0;
        for (int i = 0; i < 6000; i++) {
            ifaceSum += hotInterface(g1, i & 31);
        }
        for (int i = 0; i < 6000; i++) {
            ifaceSum += hotInterface((i & 1) == 0 ? g1 : g2, i & 31);
        }
        Greeter[] all = new Greeter[] { g1, g2, g3, g4 };
        for (int i = 0; i < 6000; i++) {
            ifaceSum += hotInterface(all[i & 3], i & 31);
        }

        System.out.println("NULL:" + nullSum + " NPE:" + npeCount);
        System.out.println("CAST:" + castSum + " CCE:" + cceCount + " ASE:" + aseCount);
        System.out.println("EA:" + eaSum + " MAT:" + mat.a + "," + mat.b);
        System.out.println("IFACE:" + ifaceSum);
    }
}
