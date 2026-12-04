import finsupport.FinalizationHelper;
import java.lang.ref.ReferenceQueue;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicBoolean heldRefFinalized = new AtomicBoolean();
    static final AtomicBoolean referentWasCleared = new AtomicBoolean();
    static final AtomicInteger droppedRefFinalized = new AtomicInteger();

    static class FinalizableWeakRef extends WeakReference<Object> {
        final boolean recordClear;

        FinalizableWeakRef(Object referent, ReferenceQueue<Object> queue, boolean recordClear) {
            super(referent, queue);
            this.recordClear = recordClear;
        }

        @Override
        protected void finalize() throws Throwable {
            if (recordClear) {
                referentWasCleared.set(get() == null);
                heldRefFinalized.set(true);
            } else {
                droppedRefFinalized.incrementAndGet();
            }
            super.finalize();
        }
    }

    static FinalizableWeakRef createWithUnreachableReferent(ReferenceQueue<Object> queue) {
        return new FinalizableWeakRef(new Object(), queue, true);
    }

    static void runHeldThenDrop() {
        ReferenceQueue<Object> queue = new ReferenceQueue<Object>();
        final FinalizableWeakRef held = createWithUnreachableReferent(queue);
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> held.get() == null && queue.poll() == held, 15000),
            "WeakReference subclass referent did not clear/enqueue while held"
        );
    }

    static void createDroppedPair() {
        new FinalizableWeakRef(new Object(), null, false);
    }

    static void testWeakReferenceSubclassFinalized() {
        runHeldThenDrop();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> heldRefFinalized.get(), 15000),
            "FinalizableWeakRef was not finalized after being dropped"
        );
        FinalizationHelper.check(
            referentWasCleared.get(),
            "FinalizableWeakRef must observe null referent in finalize()"
        );

        createDroppedPair();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> droppedRefFinalized.get() == 1, 15000),
            "immediately dropped FinalizableWeakRef was not finalized"
        );
    }

    public static void main(String[] args) {
        testWeakReferenceSubclassFinalized();
        System.out.println("JLS.12.6.FINALIZABLE_REFERENCE_SUBCLASS passed");
    }
}
