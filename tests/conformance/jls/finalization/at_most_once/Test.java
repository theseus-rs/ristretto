import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger onceCount = new AtomicInteger();
    static final AtomicInteger explicitAndGcCount = new AtomicInteger();

    static class OnceTarget {
        final AtomicInteger counter;

        OnceTarget(AtomicInteger counter) {
            this.counter = counter;
        }

        @Override
        protected void finalize() throws Throwable {
            counter.incrementAndGet();
            super.finalize();
        }

        void callFinalizeExplicitly() throws Throwable {
            finalize();
        }
    }

    static void allocOnce() {
        new OnceTarget(onceCount);
    }

    static void allocWithExplicitCall() throws Throwable {
        OnceTarget t = new OnceTarget(explicitAndGcCount);
        t.callFinalizeExplicitly();
        t.callFinalizeExplicitly();
    }

    static void testGcInvokesAtMostOnce() {
        allocOnce();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> onceCount.get() >= 1, 15000),
            "object was not finalized"
        );
        FinalizationHelper.runGcCycles(5);
        FinalizationHelper.checkEquals(onceCount.get(), 1, "GC must invoke finalize() at most once");
    }

    static void testExplicitCallDoesNotSuppressGcFinalization() throws Throwable {
        allocWithExplicitCall();
        FinalizationHelper.checkEquals(explicitAndGcCount.get(), 2, "two explicit calls");
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> explicitAndGcCount.get() >= 3, 15000),
            "JVM must still finalize once after explicit finalize() calls"
        );
        FinalizationHelper.runGcCycles(4);
        FinalizationHelper.checkEquals(explicitAndGcCount.get(), 3, "exact count after explicit + single GC finalization");
    }

    public static void main(String[] args) throws Throwable {
        testGcInvokesAtMostOnce();
        testExplicitCallDoesNotSuppressGcFinalization();
        System.out.println("JLS.12.6.AT_MOST_ONCE passed");
    }
}
