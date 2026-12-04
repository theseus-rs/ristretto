import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final int THREADS = 4;
    static final int PER_THREAD = 60;
    static final int TOTAL = THREADS * PER_THREAD;
    static final AtomicInteger finalized = new AtomicInteger();
    static final AtomicInteger doubleFinalized = new AtomicInteger();
    static volatile Object lastResurrected;

    static class StressObj {
        final int kind;
        final AtomicInteger selfCount = new AtomicInteger();

        StressObj(int kind) {
            this.kind = kind;
        }

        @Override
        protected void finalize() {
            if (selfCount.incrementAndGet() > 1) {
                doubleFinalized.incrementAndGet();
            }
            finalized.incrementAndGet();
            if (kind == 1) {
                throw new RuntimeException("stress-expected");
            } else if (kind == 2) {
                lastResurrected = this;
            }
        }
    }

    static void testConcurrentAllocationAndFinalization() throws InterruptedException {
        Thread[] workers = new Thread[THREADS];
        for (int t = 0; t < THREADS; t++) {
            final int tid = t;
            workers[t] = new Thread(() -> {
                for (int i = 0; i < PER_THREAD; i++) {
                    new StressObj((tid + i) % 3);
                }
            });
            workers[t].start();
        }
        for (Thread w : workers) {
            w.join();
        }
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> finalized.get() == TOTAL, 30000),
            "expected " + TOTAL + " finalized objects, got " + finalized.get()
        );
        lastResurrected = null;
        FinalizationHelper.runGcCycles(4);
        FinalizationHelper.checkEquals(finalized.get(), TOTAL, "exact total finalized count");
        FinalizationHelper.checkEquals(doubleFinalized.get(), 0, "zero double finalizations under concurrency");
    }

    public static void main(String[] args) throws Exception {
        testConcurrentAllocationAndFinalization();
        System.out.println("JLS.12.6.STRESS_CONCURRENT passed");
    }
}
