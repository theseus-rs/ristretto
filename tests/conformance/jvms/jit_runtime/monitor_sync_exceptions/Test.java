/**
 * Verifies monitor enter/exit balance in hot JIT-compiled methods under synchronous exceptions:
 * reentrant locks, nested multi-lock scopes, synchronized methods throwing exceptions,
 * null-receiver synchronized blocks, and exceptions unwinding out of inlined callees.
 */
public class Test {
    private static final Object LOCK_A = new Object();
    private static final Object LOCK_B = new Object();

    private static synchronized int syncMethodMayThrow(int x) {
        if ((x & 31) == 0) {
            throw new IllegalArgumentException("sync-method:" + x);
        }
        return x * 2;
    }

    private static int inlinedThrowingHelper(int x) {
        if ((x & 15) == 0) {
            throw new ArithmeticException("inlined:" + x);
        }
        return x + 3;
    }

    private static int nestedMonitorsWithExceptions(int x) {
        int acc = 0;
        synchronized (LOCK_A) {
            acc += 1;
            synchronized (LOCK_A) { // Reentrant lock
                acc += 2;
                synchronized (LOCK_B) {
                    acc += inlinedThrowingHelper(x);
                    if ((x & 63) == 1) {
                        Object o = "not-an-int";
                        acc += ((Integer) o).intValue(); // ClassCastException
                    }
                    if ((x & 63) == 2) {
                        String s = null;
                        acc += s.length(); // NullPointerException
                    }
                }
            }
        }
        return acc;
    }

    private static int syncOnPossiblyNull(Object lock, int x) {
        synchronized (lock) {
            return x + 1;
        }
    }

    public static void main(String[] args) {
        int okCount = 0;
        int iaeCount = 0;
        int aeCount = 0;
        int cceCount = 0;
        int npeCount = 0;
        int nullMonitorNpe = 0;
        long total = 0;

        for (int i = 0; i < 6000; i++) {
            try {
                total += syncMethodMayThrow(i);
                okCount++;
            } catch (IllegalArgumentException e) {
                iaeCount++;
                if (Thread.holdsLock(Test.class)) {
                    throw new AssertionError("class monitor leaked on syncMethodMayThrow");
                }
            }

            try {
                total += nestedMonitorsWithExceptions(i);
            } catch (ArithmeticException e) {
                aeCount++;
            } catch (ClassCastException e) {
                cceCount++;
            } catch (NullPointerException e) {
                npeCount++;
            }
            if (Thread.holdsLock(LOCK_A) || Thread.holdsLock(LOCK_B)) {
                throw new AssertionError("nested monitor leaked at i=" + i);
            }

            try {
                total += syncOnPossiblyNull((i & 127) == 0 ? null : LOCK_A, i);
            } catch (NullPointerException e) {
                nullMonitorNpe++;
            }
            if (Thread.holdsLock(LOCK_A)) {
                throw new AssertionError("LOCK_A leaked after syncOnPossiblyNull at i=" + i);
            }
        }

        System.out.println("SYNC_OK:" + okCount + " IAE:" + iaeCount + " AE:" + aeCount);
        System.out.println("CCE:" + cceCount + " NPE:" + npeCount + " NULLMON:" + nullMonitorNpe);
        System.out.println("TOTAL:" + total + " HELD:" + Thread.holdsLock(LOCK_A) + "," + Thread.holdsLock(LOCK_B));
    }
}
