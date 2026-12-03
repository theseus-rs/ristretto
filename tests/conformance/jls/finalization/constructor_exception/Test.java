import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger afterInitFinalized = new AtomicInteger();
    static final AtomicInteger beforeInitFinalized = new AtomicInteger();

    static class ThrowsAfterObjectInit {
        final int x;

        ThrowsAfterObjectInit() {
            // super() (Object.<init>) has already completed here.
            this.x = 123;
            throw new IllegalArgumentException("ctor failed after Object.<init>");
        }

        @Override
        protected void finalize() {
            if (x == 123) {
                afterInitFinalized.incrementAndGet();
            }
        }
    }

    static class BaseWithArg {
        BaseWithArg(int v) {
            if (v < 0) {
                throw new IllegalArgumentException("base failed");
            }
        }
    }

    static class ThrowsBeforeObjectInit extends BaseWithArg {
        private static int failBeforeSuper() {
            throw new IllegalStateException("failed evaluating super() arg");
        }

        ThrowsBeforeObjectInit() {
            super(failBeforeSuper());
        }

        @Override
        protected void finalize() {
            beforeInitFinalized.incrementAndGet();
        }
    }

    static void createAfterThrow() {
        try {
            new ThrowsAfterObjectInit();
            throw new AssertionError("expected exception");
        } catch (IllegalArgumentException expected) {
            // Expected.
        }
    }

    static void createBeforeThrow() {
        try {
            new ThrowsBeforeObjectInit();
            throw new AssertionError("expected exception");
        } catch (IllegalStateException expected) {
            // Expected.
        }
    }

    static void testThrowAfterObjectInitFinalizes() {
        createAfterThrow();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> afterInitFinalized.get() == 1, 15000),
            "object whose constructor threw after Object.<init> was not finalized"
        );
    }

    static void testThrowBeforeObjectInitDoesNotFinalize() {
        createBeforeThrow();
        FinalizationHelper.runGcCycles(5);
        FinalizationHelper.checkEquals(
            beforeInitFinalized.get(),
            0,
            "object that threw before Object.<init> completed must NOT be finalized"
        );
    }

    public static void main(String[] args) {
        testThrowAfterObjectInitFinalizes();
        testThrowBeforeObjectInitDoesNotFinalize();
        System.out.println("JLS.12.6.CONSTRUCTOR_EXCEPTION passed");
    }
}
