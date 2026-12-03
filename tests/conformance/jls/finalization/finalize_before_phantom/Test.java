import finsupport.FinalizationHelper;
import java.lang.ref.PhantomReference;
import java.lang.ref.ReferenceQueue;
import java.util.concurrent.atomic.AtomicBoolean;

public class Test {
    static volatile Target resurrected;
    static final AtomicBoolean finalized = new AtomicBoolean();
    static volatile PhantomReference<Target> phantomRef;

    static class Target {
        @Override
        protected void finalize() throws Throwable {
            resurrected = this;
            finalized.set(true);
            super.finalize();
        }
    }

    static ReferenceQueue<Target> allocWithPhantom() {
        ReferenceQueue<Target> queue = new ReferenceQueue<Target>();
        Target t = new Target();
        phantomRef = new PhantomReference<Target>(t, queue);
        return queue;
    }

    static void testPhantomWaitsForFinalizeAndResurrectionRelease() {
        ReferenceQueue<Target> queue = allocWithPhantom();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> finalized.get(), 15000),
            "target was not finalized"
        );
        FinalizationHelper.check(resurrected != null, "target must be resurrected");
        // While resurrected is strongly reachable, PhantomReference MUST NOT be enqueued.
        FinalizationHelper.runGcCycles(5);
        FinalizationHelper.check(
            queue.poll() == null,
            "PhantomReference must NOT be enqueued while resurrected object is reachable"
        );

        // Now release resurrected reference -> PhantomReference must be enqueued.
        resurrected = null;
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> queue.poll() == phantomRef, 15000),
            "PhantomReference was not enqueued after finalization and resurrection release"
        );
    }

    public static void main(String[] args) {
        testPhantomWaitsForFinalizeAndResurrectionRelease();
        System.out.println("JLS.12.6.FINALIZE_BEFORE_PHANTOM passed");
    }
}
