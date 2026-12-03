import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger finalizedIds = new AtomicInteger();
    static final AtomicInteger finalizedCount = new AtomicInteger();
    static volatile CloneTarget resurrectedClone;

    static class CloneTarget implements Cloneable {
        int id;

        CloneTarget(int id) {
            this.id = id;
        }

        CloneTarget makeClone(int newId) throws CloneNotSupportedException {
            CloneTarget copy = (CloneTarget) super.clone();
            copy.id = newId;
            return copy;
        }

        @Override
        protected void finalize() throws Throwable {
            finalizedIds.addAndGet(id);
            finalizedCount.incrementAndGet();
            if (id == 200 && resurrectedClone == null) {
                resurrectedClone = this;
            }
            super.finalize();
        }
    }

    static void allocateOriginalAndClone() throws CloneNotSupportedException {
        CloneTarget original = new CloneTarget(100);
        CloneTarget copy = original.makeClone(200);
        FinalizationHelper.check(original != copy, "clone must be a distinct object");
    }

    static void testCloneIndependentlyFinalized() throws CloneNotSupportedException {
        allocateOriginalAndClone();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> finalizedCount.get() == 2, 15000),
            "both original and clone must be finalized"
        );
        FinalizationHelper.checkEquals(finalizedIds.get(), 300, "both original(100) and clone(200) finalized");
        FinalizationHelper.check(resurrectedClone != null && resurrectedClone.id == 200, "clone resurrected");
        resurrectedClone = null;
        FinalizationHelper.runGcCycles(4);
        FinalizationHelper.checkEquals(finalizedCount.get(), 2, "neither original nor clone re-finalized");
    }

    public static void main(String[] args) throws Exception {
        testCloneIndependentlyFinalized();
        System.out.println("JLS.12.6.CLONE_FINALIZATION passed");
    }
}
