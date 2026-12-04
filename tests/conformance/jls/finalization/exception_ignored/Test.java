import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger threwRuntime = new AtomicInteger();
    static final AtomicInteger threwError = new AtomicInteger();
    static final AtomicInteger threwChecked = new AtomicInteger();
    static final AtomicInteger survivorCount = new AtomicInteger();

    static class RuntimeThrower {
        @Override
        protected void finalize() {
            threwRuntime.incrementAndGet();
            throw new IllegalStateException("expected ignored runtime exception");
        }
    }

    static class ErrorThrower {
        @Override
        protected void finalize() {
            threwError.incrementAndGet();
            throw new AssertionError("expected ignored error");
        }
    }

    static class CheckedThrower {
        @Override
        protected void finalize() throws Throwable {
            threwChecked.incrementAndGet();
            throw new Exception("expected ignored checked exception");
        }
    }

    static class Survivor {
        @Override
        protected void finalize() {
            survivorCount.incrementAndGet();
        }
    }

    static void allocateThrowers() {
        new RuntimeThrower();
        new ErrorThrower();
        new CheckedThrower();
    }

    static void allocateSurvivors() {
        for (int i = 0; i < 5; i++) {
            new Survivor();
        }
    }

    static void testExceptionsSwallowedAndFinalizerSurvives() {
        allocateThrowers();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(
                () -> threwRuntime.get() == 1 && threwError.get() == 1 && threwChecked.get() == 1,
                15000
            ),
            "throwing finalizers did not all execute"
        );
        // After throwers finish, verify the finalizer thread is still alive and processes more objects.
        allocateSurvivors();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> survivorCount.get() == 5, 15000),
            "finalizer thread stopped processing after uncaught exceptions"
        );
    }

    public static void main(String[] args) {
        testExceptionsSwallowedAndFinalizerSurvives();
        System.out.println("JLS.12.6.EXCEPTION_IGNORED passed");
    }
}
