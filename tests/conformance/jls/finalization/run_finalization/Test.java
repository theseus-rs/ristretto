import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger finalized = new AtomicInteger();

    static class Target {
        @Override
        protected void finalize() {
            finalized.incrementAndGet();
        }
    }

    static void allocateBatch(int n) {
        for (int i = 0; i < n; i++) {
            new Target();
        }
    }

    static void testSystemAndRuntimeRunFinalization() {
        // Safe to call when no finalizers are pending.
        System.runFinalization();
        Runtime.getRuntime().runFinalization();

        allocateBatch(10);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> {
                Runtime.getRuntime().runFinalization();
                return finalized.get() == 10;
            }, 15000),
            "pending finalizers did not drain via runFinalization(): got " + finalized.get()
        );
    }

    public static void main(String[] args) {
        testSystemAndRuntimeRunFinalization();
        System.out.println("JLS.12.6.RUN_FINALIZATION passed");
    }
}
