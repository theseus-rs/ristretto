package finsupport;

import java.util.concurrent.Callable;

public final class FinalizationHelper {
    private FinalizationHelper() {}

    public interface Condition {
        boolean test();
    }

    public static void check(boolean condition, String message) {
        if (!condition) {
            throw new AssertionError(message);
        }
    }

    public static void checkEquals(Object actual, Object expected, String message) {
        if (actual == null ? expected != null : !actual.equals(expected)) {
            throw new AssertionError(message + ": expected=" + expected + " actual=" + actual);
        }
    }

    public static void checkEquals(int actual, int expected, String message) {
        if (actual != expected) {
            throw new AssertionError(message + ": expected=" + expected + " actual=" + actual);
        }
    }

    public static void checkEquals(long actual, long expected, String message) {
        if (actual != expected) {
            throw new AssertionError(message + ": expected=" + expected + " actual=" + actual);
        }
    }

    /**
     * Triggers GC and finalization in bounded rounds until {@code condition} becomes true.
     */
    public static boolean awaitCondition(Condition condition, long timeoutMs) {
        long deadline = System.nanoTime() + timeoutMs * 1_000_000L;
        int round = 0;
        while (!condition.test()) {
            if (System.nanoTime() >= deadline) {
                return false;
            }
            // Small throwaway allocation encourages minor/major GC on both HotSpot and Ristretto.
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 123) {
                throw new AssertionError("unreachable");
            }
            System.gc();
            System.runFinalization();
            round++;
            try {
                Thread.sleep(round < 10 ? 5L : 20L);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return condition.test();
            }
        }
        return true;
    }

    /**
     * Runs a fixed number of GC + runFinalization cycles (used to assert something does NOT happen).
     */
    public static void runGcCycles(int cycles) {
        for (int i = 0; i < cycles; i++) {
            byte[] churn = new byte[64 * 1024];
            if (churn[0] == 123) {
                throw new AssertionError("unreachable");
            }
            System.gc();
            System.runFinalization();
            try {
                Thread.sleep(10L);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return;
            }
        }
    }

    /**
     * Prevents the compiler/JIT from keeping an allocated value alive on the caller's stack frame.
     */
    public static void allocateAndDrop(Callable<Object> factory) {
        try {
            Object obj = factory.call();
            if (obj == null) {
                throw new AssertionError("factory returned null");
            }
        } catch (RuntimeException e) {
            throw e;
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }
}
