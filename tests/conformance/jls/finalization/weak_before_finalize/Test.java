import finsupport.FinalizationHelper;
import java.lang.ref.ReferenceQueue;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    static volatile Target resurrected;
    static volatile WeakReference<Target> weakRef;
    static final AtomicBoolean weakWasNullInFinalize = new AtomicBoolean();
    static final AtomicBoolean finalized = new AtomicBoolean();

    static class Target {
        @Override
        protected void finalize() throws Throwable {
            weakWasNullInFinalize.set(weakRef.get() == null);
            resurrected = this;
            finalized.set(true);
            super.finalize();
        }
    }

    static ReferenceQueue<Target> allocWithWeak() {
        ReferenceQueue<Target> queue = new ReferenceQueue<Target>();
        Target t = new Target();
        weakRef = new WeakReference<Target>(t, queue);
        FinalizationHelper.check(weakRef.get() == t, "weakRef must point to live target");
        return queue;
    }

    static void testWeakClearedBeforeFinalizeAndResurrection() {
        ReferenceQueue<Target> queue = allocWithWeak();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> finalized.get(), 15000),
            "target was not finalized"
        );
        FinalizationHelper.check(weakWasNullInFinalize.get(), "WeakReference must be cleared before finalize() runs");
        FinalizationHelper.check(resurrected != null, "target was resurrected");
        FinalizationHelper.check(weakRef.get() == null, "WeakReference must stay null even after resurrection");
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> queue.poll() == weakRef, 15000),
            "WeakReference was not enqueued"
        );
        resurrected = null;
    }

    public static void main(String[] args) {
        testWeakClearedBeforeFinalizeAndResurrection();
        System.out.println("JLS.12.6.WEAK_BEFORE_FINALIZE passed");
    }
}
