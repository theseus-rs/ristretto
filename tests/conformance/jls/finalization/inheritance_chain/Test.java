import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final StringBuilder chainOrder = new StringBuilder();
    static final AtomicInteger chainDone = new AtomicInteger();
    static final AtomicInteger noSuperBase = new AtomicInteger();
    static final AtomicInteger noSuperSub = new AtomicInteger();
    static final AtomicInteger inheritedBase = new AtomicInteger();

    static class BaseChain {
        @Override
        protected void finalize() throws Throwable {
            synchronized (chainOrder) {
                chainOrder.append("Base");
            }
            chainDone.incrementAndGet();
            super.finalize();
        }
    }

    static class SubChain extends BaseChain {
        @Override
        protected void finalize() throws Throwable {
            try {
                synchronized (chainOrder) {
                    chainOrder.append("Sub->");
                }
            } finally {
                super.finalize();
            }
        }
    }

    static class BaseNoSuper {
        @Override
        protected void finalize() throws Throwable {
            noSuperBase.incrementAndGet();
            super.finalize();
        }
    }

    static class SubNoSuper extends BaseNoSuper {
        @Override
        protected void finalize() {
            noSuperSub.incrementAndGet();
        }
    }

    static class BaseInherited {
        @Override
        protected void finalize() throws Throwable {
            inheritedBase.incrementAndGet();
            super.finalize();
        }
    }

    static class SubInherited extends BaseInherited {
    }

    static void allocChain() { new SubChain(); }
    static void allocNoSuper() { new SubNoSuper(); }
    static void allocInherited() { new SubInherited(); }

    static void testSuperChaining() {
        allocChain();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> chainDone.get() == 1, 15000),
            "SubChain not finalized"
        );
        synchronized (chainOrder) {
            FinalizationHelper.checkEquals(chainOrder.toString(), "Sub->Base", "super.finalize() order");
        }
    }

    static void testOverrideWithoutSuper() {
        allocNoSuper();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> noSuperSub.get() == 1, 15000),
            "SubNoSuper not finalized"
        );
        FinalizationHelper.runGcCycles(3);
        FinalizationHelper.checkEquals(noSuperBase.get(), 0, "super.finalize() must not run implicitly");
    }

    static void testInheritedFinalize() {
        allocInherited();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> inheritedBase.get() == 1, 15000),
            "inherited finalize() did not run"
        );
    }

    public static void main(String[] args) {
        testSuperChaining();
        testOverrideWithoutSuper();
        testInheritedFinalize();
        System.out.println("JLS.12.6.INHERITANCE_CHAIN passed");
    }
}
