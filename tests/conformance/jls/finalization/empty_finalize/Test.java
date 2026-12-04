import finsupport.FinalizationHelper;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger subFinalized = new AtomicInteger();

    static class EmptyFinalize {
        @Override
        protected void finalize() {
        }
    }

    static class SubOfEmpty extends EmptyFinalize {
        @Override
        protected void finalize() {
            subFinalized.incrementAndGet();
        }
    }

    static WeakReference<EmptyFinalize> allocEmpty() {
        return new WeakReference<EmptyFinalize>(new EmptyFinalize());
    }

    static void allocSubOfEmpty() {
        new SubOfEmpty();
    }

    static void testEmptyAndSubclassOverride() {
        WeakReference<EmptyFinalize> emptyRef = allocEmpty();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> emptyRef.get() == null, 15000),
            "EmptyFinalize instance was not collected"
        );
        allocSubOfEmpty();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> subFinalized.get() == 1, 15000),
            "SubOfEmpty instance was not finalized"
        );
    }

    public static void main(String[] args) {
        testEmptyAndSubclassOverride();
        System.out.println("JLS.12.6.EMPTY_FINALIZE passed");
    }
}
