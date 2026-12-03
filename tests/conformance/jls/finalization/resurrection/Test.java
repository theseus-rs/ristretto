import finsupport.FinalizationHelper;
import java.lang.ref.WeakReference;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger finalizeCount = new AtomicInteger();
    static volatile Phoenix resurrected;
    static volatile int originalIdentityHash;

    static class Phoenix {
        final String tag;
        int mutations;

        Phoenix(String tag) {
            this.tag = tag;
            this.mutations = 1;
        }

        @Override
        protected void finalize() throws Throwable {
            finalizeCount.incrementAndGet();
            resurrected = this;
            super.finalize();
        }
    }

    static void allocatePhoenix() {
        Phoenix p = new Phoenix("risen");
        originalIdentityHash = System.identityHashCode(p);
    }

    static void testResurrectionAndSecondDeath() {
        allocatePhoenix();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> resurrected != null, 15000),
            "Phoenix was not resurrected in finalize()"
        );
        FinalizationHelper.checkEquals(finalizeCount.get(), 1, "finalized once");
        FinalizationHelper.checkEquals(resurrected.tag, "risen", "resurrected field intact");
        FinalizationHelper.checkEquals(
            System.identityHashCode(resurrected),
            originalIdentityHash,
            "resurrected identity preserved"
        );
        resurrected.mutations = 77;
        FinalizationHelper.checkEquals(resurrected.mutations, 77, "resurrected object still mutable");

        WeakReference<Phoenix> secondWeak = new WeakReference<Phoenix>(resurrected);
        resurrected = null;

        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> secondWeak.get() == null, 15000),
            "released resurrected object was not collected"
        );
        FinalizationHelper.runGcCycles(4);
        FinalizationHelper.checkEquals(finalizeCount.get(), 1, "resurrected object must NOT be finalized a second time");
        FinalizationHelper.check(resurrected == null, "must not resurrect a second time");
    }

    public static void main(String[] args) {
        testResurrectionAndSecondDeath();
        System.out.println("JLS.12.6.RESURRECTION passed");
    }
}
