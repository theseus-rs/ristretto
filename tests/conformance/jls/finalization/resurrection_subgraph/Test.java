import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static volatile Root resurrectedRoot;
    static final AtomicInteger rootFinalized = new AtomicInteger();

    static class Leaf {
        final int[] data;
        final String label;

        Leaf(String label, int[] data) {
            this.label = label;
            this.data = data;
        }
    }

    static class Mid {
        final Leaf leaf;

        Mid(Leaf leaf) {
            this.leaf = leaf;
        }
    }

    static class Root {
        final Mid mid;

        Root(Mid mid) {
            this.mid = mid;
        }

        @Override
        protected void finalize() throws Throwable {
            rootFinalized.incrementAndGet();
            resurrectedRoot = this;
            super.finalize();
        }
    }

    static void allocateGraph() {
        new Root(new Mid(new Leaf("deep-leaf", new int[]{3, 1, 4, 1, 5})));
    }

    static void testSubgraphPreserved() {
        allocateGraph();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> resurrectedRoot != null, 15000),
            "root not resurrected"
        );
        FinalizationHelper.checkEquals(rootFinalized.get(), 1, "root finalized once");
        FinalizationHelper.checkEquals(resurrectedRoot.mid.leaf.label, "deep-leaf", "leaf label preserved");
        int sum = 0;
        for (int v : resurrectedRoot.mid.leaf.data) {
            sum += v;
        }
        FinalizationHelper.checkEquals(sum, 14, "leaf array contents preserved");
        resurrectedRoot = null;
    }

    public static void main(String[] args) {
        testSubgraphPreserved();
        System.out.println("JLS.12.6.RESURRECTION_SUBGRAPH passed");
    }
}
