public class Test {
    static {
        System.loadLibrary("jni_refs_gc");
    }

    private static native long newGlobal(Object obj);
    private static native void deleteGlobal(long handle);
    private static native long newWeak(Object obj);
    private static native void deleteWeak(long handle);
    private static native int refType(long handle);
    private static native int localRefType(Object obj);
    private static native boolean isSameHandle(long h1, long h2);
    private static native boolean isHandleNull(long handle);
    private static native Object upgradeToLocal(long handle);
    private static native long upgradeToGlobal(long handle);
    private static native boolean nullRefBehavior();

    static final class Payload {
        final int id;
        final byte[] data;
        Payload(int id) {
            this.id = id;
            this.data = new byte[1024];
            this.data[0] = (byte) id;
        }
    }

    private static long[] createPinnedPair(int id) {
        Payload p = new Payload(id);
        long g = newGlobal(p);
        long w = newWeak(p);
        if (!isSameHandle(g, w)) {
            throw new AssertionError("global and weak refs must refer to same object");
        }
        return new long[] { g, w };
    }

    private static void churnHeap() {
        byte[][] sink = new byte[64][];
        for (int i = 0; i < sink.length; i++) {
            sink[i] = new byte[8192];
        }
        if (sink[0].length == 0) {
            throw new AssertionError("impossible");
        }
    }

    public static void main(String[] args) throws Exception {
        System.out.println("NULL_BEHAVIOR:" + nullRefBehavior());

        String sample = "ref-type-check";
        long gSample = newGlobal(sample);
        long wSample = newWeak(sample);
        // JNI enum values: Invalid=0, Local=1, Global=2, WeakGlobal=3
        System.out.println("TYPES:" + localRefType(sample) + "," + refType(gSample) + "," + refType(wSample));
        System.out.println("SAME:" + isSameHandle(gSample, wSample));
        deleteWeak(wSample);
        deleteGlobal(gSample);

        // 1. Global ref keeps object alive across GC pressure; weak ref upgrades cleanly.
        long[] pair = createPinnedPair(42);
        long g = pair[0];
        long w = pair[1];
        for (int i = 0; i < 5; i++) {
            churnHeap();
            System.gc();
        }
        boolean aliveWhilePinned = !isHandleNull(w);
        Payload upgraded = (Payload) upgradeToLocal(w);
        long g2 = upgradeToGlobal(w);
        boolean upgradedOk = upgraded != null && upgraded.id == 42 && g2 != 0 && isSameHandle(g, g2);
        upgraded = null;
        deleteGlobal(g2);
        System.out.println("PINNED_ALIVE:" + aliveWhilePinned + "|UPGRADED:" + upgradedOk);

        // 2. Deleting global ref allows GC to reclaim object and clear jweak.
        deleteGlobal(g);
        long deadline = System.currentTimeMillis() + 15000;
        while (!isHandleNull(w) && System.currentTimeMillis() < deadline) {
            churnHeap();
            System.gc();
            Thread.sleep(10);
        }
        boolean cleared = isHandleNull(w);
        boolean localUpgradeAfterGcNull = (upgradeToLocal(w) == null);
        long gAfterGc = upgradeToGlobal(w);
        boolean globalUpgradeAfterGcNull = (gAfterGc == 0);
        if (gAfterGc != 0) {
            deleteGlobal(gAfterGc);
        }
        deleteWeak(w);
        System.out.println("CLEARED:" + cleared + "|LOCAL_NULL:" + localUpgradeAfterGcNull + "|GLOBAL_NULL:" + globalUpgradeAfterGcNull);

        // 3. Bulk 256 global + weak refs creation, cross-equality, and cleanup.
        int count = 256;
        long[] globals = new long[count];
        long[] weaks = new long[count];
        for (int i = 0; i < count; i++) {
            Payload p = new Payload(i);
            globals[i] = newGlobal(p);
            weaks[i] = newWeak(p);
        }
        int matches = 0;
        int distinct = 0;
        for (int i = 0; i < count; i++) {
            if (isSameHandle(globals[i], weaks[i])) {
                matches++;
            }
            if (i > 0 && !isSameHandle(globals[i], globals[i - 1])) {
                distinct++;
            }
        }
        for (int i = 0; i < count; i++) {
            deleteWeak(weaks[i]);
            deleteGlobal(globals[i]);
        }
        System.out.println("BULK:" + matches + "/" + distinct);
    }
}
