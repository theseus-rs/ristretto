import java.util.concurrent.atomic.AtomicIntegerArray;
import java.util.concurrent.atomic.AtomicLongArray;
import java.util.concurrent.atomic.AtomicReferenceArray;

public class Test {
    static int plainData = 0;

    public static void main(String[] args) throws Exception {
        // 1. AtomicIntegerArray volatile & lazySet (ordered release) happens-before publishing.
        final AtomicIntegerArray intArr = new AtomicIntegerArray(4);
        for (int iter = 1; iter <= 150; iter++) {
            plainData = 0;
            intArr.set(2, 0);
            final int v = iter;
            Thread writer = new Thread(new Runnable() {
                public void run() {
                    plainData = v;
                    if ((v & 1) == 0) {
                        intArr.set(2, v);
                    } else {
                        intArr.lazySet(2, v);
                    }
                }
            });
            writer.start();
            while (intArr.get(2) != v) {
                Thread.yield();
            }
            if (plainData != v) {
                throw new AssertionError("stale plain read after AtomicIntegerArray publish: " + plainData + " != " + v);
            }
            writer.join();
        }

        // 2. AtomicLongArray volatile/lazySet ordering + 64-bit atomicity (no torn halves).
        final AtomicLongArray longArr = new AtomicLongArray(2);
        final long p1 = 0x1122334455667788L;
        final long p2 = 0xAABBCCDDEEFF0011L;
        longArr.set(1, p1);
        final Throwable[] error = new Throwable[1];
        Thread longWriter = new Thread(new Runnable() {
            public void run() {
                for (int i = 0; i < 4000; i++) {
                    long val = ((i & 1) == 0) ? p1 : p2;
                    if ((i & 3) == 0) {
                        longArr.lazySet(1, val);
                    } else {
                        longArr.set(1, val);
                    }
                }
            }
        });
        Thread longReader = new Thread(new Runnable() {
            public void run() {
                for (int i = 0; i < 4000; i++) {
                    long obs = longArr.get(1);
                    if (obs != p1 && obs != p2) {
                        error[0] = new AssertionError("torn 64-bit read in AtomicLongArray: " + Long.toHexString(obs));
                        return;
                    }
                }
            }
        });
        longWriter.start();
        longReader.start();
        longWriter.join();
        longReader.join();
        if (error[0] != null) {
            throw new AssertionError(error[0]);
        }

        // 3. AtomicReferenceArray volatile & lazySet ordering.
        final AtomicReferenceArray<String> refArr = new AtomicReferenceArray<String>(2);
        for (int iter = 1; iter <= 150; iter++) {
            plainData = 0;
            refArr.set(0, null);
            final int v = iter;
            final String tag = "s" + v;
            Thread writer = new Thread(new Runnable() {
                public void run() {
                    plainData = v;
                    if ((v & 1) == 0) {
                        refArr.set(0, tag);
                    } else {
                        refArr.lazySet(0, tag);
                    }
                }
            });
            writer.start();
            while (refArr.get(0) == null) {
                Thread.yield();
            }
            if (!tag.equals(refArr.get(0)) || plainData != v) {
                throw new AssertionError("stale read after AtomicReferenceArray publish");
            }
            writer.join();
        }

        System.out.println("JLS.17.4.ATOMIC_ARRAY_AND_ORDERING passed");
    }
}
