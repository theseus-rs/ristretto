import finsupport.FinalizationHelper;
import java.lang.ref.Reference;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger prematureFinalizations = new AtomicInteger();
    static final AtomicInteger totalFinalizations = new AtomicInteger();

    static class ResourceHolder {
        volatile boolean active = true;

        int useResource() {
            return active ? 42 : -1;
        }

        @Override
        protected void finalize() {
            if (active) {
                prematureFinalizations.incrementAndGet();
            }
            totalFinalizations.incrementAndGet();
        }
    }

    static int exerciseWithFence() {
        ResourceHolder holder = new ResourceHolder();
        try {
            // Trigger GC while holder is still logically needed until after reachabilityFence.
            FinalizationHelper.runGcCycles(3);
            int val = holder.useResource();
            FinalizationHelper.checkEquals(val, 42, "resource must stay active before fence");
            holder.active = false;
            return val;
        } finally {
            Reference.reachabilityFence(holder);
        }
    }

    static void testFencePreventsPrematureFinalization() {
        int sum = 0;
        for (int i = 0; i < 20; i++) {
            sum += exerciseWithFence();
        }
        FinalizationHelper.checkEquals(sum, 20 * 42, "loop sum");
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> totalFinalizations.get() == 20, 15000),
            "holders were not finalized after leaving fence scope: " + totalFinalizations.get()
        );
        FinalizationHelper.checkEquals(
            prematureFinalizations.get(),
            0,
            "reachabilityFence failed to prevent premature finalization"
        );
    }

    static void testFenceNullSafe() {
        Reference.reachabilityFence(null);
    }

    public static void main(String[] args) {
        testFenceNullSafe();
        testFencePreventsPrematureFinalization();
        System.out.println("JLS.12.6.REACHABILITY_FENCE passed");
    }
}
