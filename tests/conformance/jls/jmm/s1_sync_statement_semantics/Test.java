import support.Checks;

public class Test {
    static int evalCount = 0;

    static Object getLockOnce(Object lock) {
        evalCount++;
        return lock;
    }

    static Object throwBeforeLock() {
        throw new IllegalStateException("expr failed");
    }

    static int exitByReturn(Object lock) {
        synchronized (lock) {
            Checks.assertTrue(Thread.holdsLock(lock), "held before return");
            return 42;
        }
    }

    public static void main(String[] args) {
        // 1) Null monitor throws NPE
        Object nullLock = null;
        Checks.assertThrows(NullPointerException.class, () -> {
            synchronized (nullLock) {
                throw new AssertionError("unreachable");
            }
        }, "synchronized(null) throws NPE");

        // 2) Expression evaluated exactly once
        Object lockA = new Object();
        synchronized (getLockOnce(lockA)) {
            Checks.assertTrue(Thread.holdsLock(lockA), "holds lockA");
        }
        Checks.assertEquals(evalCount, 1, "monitor expression evaluated once");
        Checks.assertFalse(Thread.holdsLock(lockA), "lockA released");

        // 3) Expression throwing does not acquire any lock
        Checks.assertThrows(IllegalStateException.class, () -> {
            synchronized (throwBeforeLock()) {
                throw new AssertionError("unreachable");
            }
        }, "exception in monitor expression propagates");

        // 4) Reassigning local lock reference inside synchronized block unlocks the ORIGINAL monitor
        Object orig = new Object();
        Object replacement = new Object();
        Object ref = orig;
        synchronized (ref) {
            ref = replacement;
            Checks.assertTrue(Thread.holdsLock(orig), "still holds orig after reassignment");
            Checks.assertFalse(Thread.holdsLock(replacement), "does not hold replacement");
        }
        Checks.assertFalse(Thread.holdsLock(orig), "orig unlocked on exit despite reassignment");
        Checks.assertFalse(Thread.holdsLock(replacement), "replacement never locked");

        // 5) Abrupt completion via return, break, continue, and exception all release the monitor
        Checks.assertEquals(exitByReturn(lockA), 42, "return inside synchronized");
        Checks.assertFalse(Thread.holdsLock(lockA), "released after return");

        label:
        for (int i = 0; i < 3; i++) {
            synchronized (lockA) {
                Checks.assertTrue(Thread.holdsLock(lockA), "held in loop");
                if (i == 0) continue;
                if (i == 1) break label;
            }
        }
        Checks.assertFalse(Thread.holdsLock(lockA), "released after continue/break");

        Checks.assertThrows(RuntimeException.class, () -> {
            synchronized (lockA) {
                Checks.assertTrue(Thread.holdsLock(lockA), "held before throw");
                throw new RuntimeException("boom");
            }
        }, "exception propagates from synchronized block");
        Checks.assertFalse(Thread.holdsLock(lockA), "released after exception");

        System.out.println("JLS.17.1.SYNC_STATEMENT_SEMANTICS passed");
    }
}
