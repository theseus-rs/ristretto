import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final AtomicInteger mutualMask = new AtomicInteger();
    static final AtomicInteger mutualCount = new AtomicInteger();
    static final AtomicInteger threeMask = new AtomicInteger();
    static final AtomicInteger threeCount = new AtomicInteger();

    static class Node {
        final int bit;
        final AtomicInteger mask;
        final AtomicInteger count;
        Node next;

        Node(int bit, AtomicInteger mask, AtomicInteger count) {
            this.bit = bit;
            this.mask = mask;
            this.count = count;
        }

        @Override
        protected void finalize() throws Throwable {
            mask.getAndAccumulate(bit, (a, b) -> a | b);
            count.incrementAndGet();
            super.finalize();
        }
    }

    static void allocMutual() {
        Node a = new Node(1, mutualMask, mutualCount);
        Node b = new Node(2, mutualMask, mutualCount);
        a.next = b;
        b.next = a;
    }

    static void allocThree() {
        Node a = new Node(1, threeMask, threeCount);
        Node b = new Node(2, threeMask, threeCount);
        Node c = new Node(4, threeMask, threeCount);
        a.next = b;
        b.next = c;
        c.next = a;
    }

    static void testMutualCycle() {
        allocMutual();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> mutualCount.get() == 2, 15000),
            "mutual cycle nodes not finalized"
        );
        FinalizationHelper.runGcCycles(3);
        FinalizationHelper.checkEquals(mutualMask.get(), 3, "both cycle nodes finalized");
        FinalizationHelper.checkEquals(mutualCount.get(), 2, "each node finalized once");
    }

    static void testThreeNodeCycle() {
        allocThree();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> threeCount.get() == 3, 15000),
            "3-node cycle not finalized"
        );
        FinalizationHelper.runGcCycles(3);
        FinalizationHelper.checkEquals(threeMask.get(), 7, "all 3 cycle nodes finalized");
        FinalizationHelper.checkEquals(threeCount.get(), 3, "each node finalized once");
    }

    public static void main(String[] args) {
        testMutualCycle();
        testThreeNodeCycle();
        System.out.println("JLS.12.6.CYCLIC_FINALIZABLE_GRAPH passed");
    }
}
