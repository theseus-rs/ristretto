import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger loopFinalized = new AtomicInteger();
    static final AtomicInteger exFinalized = new AtomicInteger();
    static final AtomicInteger doubleFinalized = new AtomicInteger();

    static class HotTarget {
        final AtomicInteger counter;
        final AtomicInteger selfCount = new AtomicInteger();
        final int value;

        HotTarget(int value, AtomicInteger counter) {
            this.value = value;
            this.counter = counter;
        }

        @Override
        protected void finalize() {
            if (selfCount.incrementAndGet() > 1) {
                doubleFinalized.incrementAndGet();
            }
            counter.incrementAndGet();
        }
    }

    static int hotFactory(int n) {
        int acc = 0;
        for (int i = 0; i < n; i++) {
            HotTarget t = new HotTarget(i, loopFinalized);
            acc += t.value;
        }
        return acc;
    }

    static int hotExceptionPath(int i) {
        HotTarget t = new HotTarget(i, exFinalized);
        if ((i & 1) == 0) {
            throw new IllegalStateException("even:" + t.value);
        }
        return t.value;
    }

    static void testHotLoopFinalization() {
        final int N = 200;
        int sum = hotFactory(N);
        FinalizationHelper.checkEquals(sum, N * (N - 1) / 2, "hotFactory sum");
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> loopFinalized.get() == N, 20000),
            "not all hot-loop finalizable objects finalized: " + loopFinalized.get() + "/" + N
        );
        FinalizationHelper.checkEquals(doubleFinalized.get(), 0, "no double finalization in hot loop");
    }

    static void testExceptionPathFinalization() {
        final int N = 100;
        int caught = 0;
        for (int i = 0; i < N; i++) {
            try {
                hotExceptionPath(i);
            } catch (IllegalStateException e) {
                caught++;
            }
        }
        FinalizationHelper.checkEquals(caught, N / 2, "caught count");
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> exFinalized.get() == N, 20000),
            "not all exception-path objects finalized: " + exFinalized.get() + "/" + N
        );
        FinalizationHelper.checkEquals(doubleFinalized.get(), 0, "no double finalization on exception paths");
    }

    public static void main(String[] args) {
        testHotLoopFinalization();
        testExceptionPathFinalization();
        System.out.println("JLS.12.6.JIT_REACHABILITY passed");
    }
}
