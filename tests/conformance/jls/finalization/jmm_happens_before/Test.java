import finsupport.FinalizationHelper;
import java.util.concurrent.atomic.AtomicInteger;

public class Test {
    static final int COUNT = 64;
    static final AtomicInteger finalized = new AtomicInteger();
    static final AtomicInteger mismatches = new AtomicInteger();

    static class Published {
        final int finalField;
        int plainInt;
        long plainLong;
        String plainStr;

        Published(int id) {
            this.finalField = id * 3 + 7;
            this.plainInt = id * 11 + 5;
            this.plainLong = ((long) id << 20) | 0xCAFEBABEL;
            this.plainStr = "obj-" + id;
        }

        @Override
        protected void finalize() throws Throwable {
            int id = (finalField - 7) / 3;
            if (plainInt != id * 11 + 5
                || plainLong != (((long) id << 20) | 0xCAFEBABEL)
                || !("obj-" + id).equals(plainStr)) {
                mismatches.incrementAndGet();
            }
            finalized.incrementAndGet();
            super.finalize();
        }
    }

    static void allocMany() {
        for (int i = 0; i < COUNT; i++) {
            new Published(i);
        }
    }

    static void testConstructorHappensBeforeFinalize() {
        allocMany();
        FinalizationHelper.check(
            FinalizationHelper.awaitCondition(() -> finalized.get() == COUNT, 15000),
            "not all Published objects finalized: " + finalized.get()
        );
        FinalizationHelper.checkEquals(mismatches.get(), 0, "JLS 17.4.5 happens-before field visibility violated");
    }

    public static void main(String[] args) {
        testConstructorHappensBeforeFinalize();
        System.out.println("JLS.12.6.JMM_HAPPENS_BEFORE passed");
    }
}
