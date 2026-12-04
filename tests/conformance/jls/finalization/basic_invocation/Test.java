import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger finalizedCount = new AtomicInteger();
    static volatile int observedPayload = -1;
    static final AtomicInteger reachableFinalized = new AtomicInteger();

    static class Target {
        final int payload;
        final AtomicInteger counter;

        Target(int payload, AtomicInteger counter) {
            this.payload = payload;
            this.counter = counter;
        }

        @Override
        protected void finalize() throws Throwable {
            observedPayload = payload;
            counter.incrementAndGet();
            super.finalize();
        }
    }

    static void allocateUnreachable() {
        new Target(4242, finalizedCount);
    }

    static void testUnreachableFinalized() {
        allocateUnreachable();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> finalizedCount.get() == 1, 15000),
            "unreachable object was not finalized"
        );
        FinalizationHelper.checkEquals(observedPayload, 4242, "payload visible in finalize");
        FinalizationHelper.checkEquals(finalizedCount.get(), 1, "finalized count");
    }

    static void testReachableNotFinalized() {
        Target live = new Target(99, reachableFinalized);
        FinalizationHelper.runGcCycles(5);
        FinalizationHelper.checkEquals(reachableFinalized.get(), 0, "reachable object finalized prematurely");
        FinalizationHelper.checkEquals(live.payload, 99, "keep live strongly reachable");
    }

    public static void main(String[] args) {
        testUnreachableFinalized();
        testReachableNotFinalized();
        System.out.println("JLS.12.6.BASIC_INVOCATION passed");
    }
}
