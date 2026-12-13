import java.lang.ref.WeakReference;

public class Test {
    static {
        System.loadLibrary("jni_jweak");
    }

    private static native long createJweak(Object obj);
    private static native boolean isJweakNull(long handle);
    private static native boolean canUpgradeJweak(long handle);
    private static native boolean jweakSameAs(long handle1, long handle2);
    private static native void deleteJweak(long handle);

    static volatile int finalized = 0;
    static volatile Object resurrected = null;
    static volatile Object liveAnchor = null;
    static WeakReference<Object> javaWeak = null;
    static long finalizableJweak = 0;

    static class FinalizableObj {
        @Override
        protected void finalize() throws Throwable {
            // Publish `resurrected` before incrementing `finalized` so the main thread
            // observing `finalized != 0` is guaranteed by the JMM to see `resurrected != null`.
            resurrected = this;
            finalized++;
            super.finalize();
        }
    }

    private static void allocateFinalizable() {
        FinalizableObj obj = new FinalizableObj();
        liveAnchor = obj;
        javaWeak = new WeakReference<Object>(obj);
        finalizableJweak = createJweak(obj);
        if (isJweakNull(finalizableJweak) || !canUpgradeJweak(finalizableJweak)) {
            liveAnchor = null;
            throw new AssertionError("live jweak must not be null");
        }
        liveAnchor = null;
    }

    private static long[] allocateNonFinalizablePair() {
        Object obj = new Object();
        liveAnchor = obj;
        long w1 = createJweak(obj);
        long w2 = createJweak(obj);
        if (!jweakSameAs(w1, w2) || isJweakNull(w1)) {
            liveAnchor = null;
            throw new AssertionError("live pair mismatch");
        }
        liveAnchor = null;
        return new long[] { w1, w2 };
    }

    public static void main(String[] args) throws Exception {
        // 1. jweak must survive finalization (phantom-strength), outliving WeakReference.
        allocateFinalizable();
        long deadline = System.currentTimeMillis() + 15000;
        while (finalized == 0 && System.currentTimeMillis() < deadline) {
            System.gc();
            System.runFinalization();
            Thread.sleep(10);
        }
        if (finalized != 1 || resurrected == null) {
            throw new AssertionError("finalizer did not run");
        }
        boolean javaWeakCleared = (javaWeak.get() == null);
        boolean jweakSurvived = !isJweakNull(finalizableJweak) && canUpgradeJweak(finalizableJweak);
        if (!javaWeakCleared || !jweakSurvived) {
            throw new AssertionError("ordering failed: javaWeakCleared=" + javaWeakCleared + " jweakSurvived=" + jweakSurvived);
        }

        // Release resurrected strong ref; finalize() won't run again, so jweak must now clear.
        resurrected = null;
        deadline = System.currentTimeMillis() + 15000;
        while (!isJweakNull(finalizableJweak) && System.currentTimeMillis() < deadline) {
            System.gc();
            Thread.sleep(10);
        }
        boolean jweakClearedAfterFin = isJweakNull(finalizableJweak) && !canUpgradeJweak(finalizableJweak);
        deleteJweak(finalizableJweak);
        if (!jweakClearedAfterFin) {
            throw new AssertionError("jweak did not clear after finalization completed");
        }

        // 2. Repeated IsSameObject(jweak, NULL) / IsSameObject(w1, w2) must not resurrect.
        long[] pair = allocateNonFinalizablePair();
        final long w1 = pair[0];
        final long w2 = pair[1];
        deadline = System.currentTimeMillis() + 15000;
        while (!isJweakNull(w1) && System.currentTimeMillis() < deadline) {
            if (!jweakSameAs(w1, w2)) {
                throw new AssertionError("pair diverged");
            }
            System.gc();
            Thread.sleep(5);
        }
        boolean bothCleared = isJweakNull(w1) && isJweakNull(w2) && jweakSameAs(w1, w2);
        deleteJweak(w1);
        deleteJweak(w2);
        if (!bothCleared) {
            throw new AssertionError("IsSameObject prevented jweak clearing");
        }

        System.out.println("JWEAK_OK:weakCleared=" + javaWeakCleared + ",survivedFin=" + jweakSurvived + ",clearedAfterFin=" + jweakClearedAfterFin + ",nonResurrect=" + bothCleared);
    }
}
