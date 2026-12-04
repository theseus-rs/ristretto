import finsupport.FinalizationHelper;
import java.lang.ref.Cleaner;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final Cleaner CLEANER = Cleaner.create();

    static void registerAndDrop(final AtomicInteger counter) {
        Object obj = new Object();
        CLEANER.register(obj, () -> counter.incrementAndGet());
    }

    static void testAutomaticClean() {
        final AtomicInteger cleaned = new AtomicInteger();
        registerAndDrop(cleaned);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> cleaned.get() == 1, 15000),
            "Cleaner action did not run on GC"
        );
        FinalizationHelper.runGcCycles(3);
        FinalizationHelper.checkEquals(cleaned.get(), 1, "Cleaner action must run at most once");
    }

    static void testExplicitCleanIdempotent() {
        final AtomicInteger cleaned = new AtomicInteger();
        Object obj = new Object();
        Cleaner.Cleanable cleanable = CLEANER.register(obj, () -> cleaned.incrementAndGet());
        cleanable.clean();
        cleanable.clean();
        cleanable.clean();
        FinalizationHelper.checkEquals(cleaned.get(), 1, "explicit clean() must be idempotent");
        obj = null;
        FinalizationHelper.runGcCycles(4);
        FinalizationHelper.checkEquals(cleaned.get(), 1, "GC must not re-run explicitly cleaned action");
    }

    static void testExceptionIsolated() {
        final AtomicInteger threw = new AtomicInteger();
        final AtomicInteger afterThrow = new AtomicInteger();
        Object a = new Object();
        CLEANER.register(a, () -> {
            threw.incrementAndGet();
            throw new RuntimeException("expected cleaner failure");
        });
        a = null;
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> threw.get() == 1, 15000),
            "throwing Cleaner action did not run"
        );
        registerAndDrop(afterThrow);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> afterThrow.get() == 1, 15000),
            "Cleaner stopped running after throwing action"
        );
    }

    public static void main(String[] args) {
        testAutomaticClean();
        testExplicitCleanIdempotent();
        testExceptionIsolated();
        System.out.println("JLS.12.6.CLEANER_LIFECYCLE passed");
    }
}
