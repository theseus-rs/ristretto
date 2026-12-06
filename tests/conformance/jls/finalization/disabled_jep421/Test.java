import finsupport.FinalizationHelper;
import java.lang.ref.Cleaner;
import java.lang.ref.PhantomReference;
import java.lang.ref.Reference;
import java.lang.ref.ReferenceQueue;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger finalized = new AtomicInteger();

    static class DisabledTarget {
        @Override
        protected void finalize() {
            finalized.incrementAndGet();
        }
    }

    static WeakReference<DisabledTarget> allocTarget(ReferenceQueue<DisabledTarget> q) {
        return new WeakReference<DisabledTarget>(new DisabledTarget(), q);
    }

    static PhantomReference<DisabledTarget> allocPhantom(ReferenceQueue<DisabledTarget> q) {
        DisabledTarget target = new DisabledTarget();
        PhantomReference<DisabledTarget> phantom = new PhantomReference<>(target, q);
        FinalizationHelper.check(phantom.refersTo(target), "phantom lost a strongly reachable target");
        Reference.reachabilityFence(target);
        return phantom;
    }

    static void testFinalizeSkippedWhenDisabled() {
        ReferenceQueue<DisabledTarget> q = new ReferenceQueue<DisabledTarget>();
        WeakReference<DisabledTarget> weak = allocTarget(q);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> weak.get() == null && q.poll() == weak, 15000),
            "WeakReference must still clear and enqueue when --finalization=disabled"
        );
        FinalizationHelper.runGcCycles(5);
        FinalizationHelper.checkEquals(
            finalized.get(),
            0,
            "finalize() must NEVER run when --finalization=disabled (JEP 421)"
        );
    }

    static void testReferencesAndCleanerStillWork() throws InterruptedException {
        ReferenceQueue<DisabledTarget> pq = new ReferenceQueue<DisabledTarget>();
        PhantomReference<DisabledTarget> phantom = allocPhantom(pq);
        int requests = 0;
        long deadline = System.nanoTime() + 15_000_000_000L;
        Reference<? extends DisabledTarget> delivered;
        do {
            requests++;
            System.gc();
            delivered = pq.remove(100);
        } while (delivered == null && System.nanoTime() < deadline);
        if (!phantom.refersTo(null)) {
            long total = 0;
            for (java.lang.management.GarbageCollectorMXBean collector : java.lang.management.ManagementFactory.getGarbageCollectorMXBeans()) {
                total += collector.getCollectionCount();
            }
            throw new AssertionError("phantom referent still reachable after " + requests + " explicit collections, completed since startup: " + total);
        }
        FinalizationHelper.check(delivered == phantom, "cleared phantom was never delivered to its queue");
        FinalizationHelper.check(pq.poll() == null, "phantom was delivered twice");

        Cleaner cleaner = Cleaner.create();
        final AtomicInteger cleaned = new AtomicInteger();
        registerCleanerTarget(cleaner, cleaned);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> cleaned.get() == 1, 15000),
            "Cleaner must still run when --finalization=disabled"
        );
        FinalizationHelper.checkEquals(finalized.get(), 0, "finalize() still must not have run");
    }

    static void registerCleanerTarget(Cleaner cleaner, final AtomicInteger cleaned) {
        cleaner.register(new Object(), () -> cleaned.incrementAndGet());
    }

    public static void main(String[] args) throws InterruptedException {
        testFinalizeSkippedWhenDisabled();
        testReferencesAndCleanerStillWork();
        System.out.println("JLS.12.6.DISABLED_JEP421 passed");
    }
}
