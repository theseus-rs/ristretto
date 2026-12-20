/**
 * Verifies OSR (on-stack replacement) entry combined with intra-loop, cross-loop,
 * and cross-frame exception handler transitions, local-slot preservation (including
 * two-slot long/double locals), and monitor release on OSR unwind.
 */
public class Test {
    private static final Object OSR_LOCK = new Object();

    static final class LoopSignalException extends Exception {
        final int code;

        LoopSignalException(int code) {
            this.code = code;
        }
    }

    private static long osrWithInternalCatch(int limit) {
        long acc = 17L;
        double dacc = 1.5;
        String tag = "osr-ok";
        int caught = 0;
        for (int i = 0; i < limit; i++) {
            try {
                acc += (i * 3L) ^ (acc >>> 5);
                dacc += (i & 3) * 0.25;
                if (i == 50000 || i == 100000 || i == 150000) {
                    throw new LoopSignalException(i);
                }
                if (i == 120000) {
                    int[] a = new int[2];
                    acc += a[i]; // AIOOBE inside OSR loop
                }
            } catch (LoopSignalException e) {
                caught += e.code;
                acc ^= e.code * 7L;
            } catch (ArrayIndexOutOfBoundsException e) {
                caught += 13;
                acc += 99L;
            }
        }
        if (!"osr-ok".equals(tag)) {
            throw new AssertionError("local ref corrupted across OSR catch");
        }
        return acc ^ Double.doubleToLongBits(dacc) ^ caught;
    }

    private static long osrThrowOutToEnclosingHandler(int limit) {
        long total = 0L;
        int phase = 0;
        try {
            synchronized (OSR_LOCK) {
                for (int i = 1; i <= limit; i++) {
                    total += i * 5L;
                    if (i == limit - 7) {
                        phase = 1;
                        throw new IllegalStateException("escape-osr:" + i);
                    }
                }
            }
        } catch (IllegalStateException e) {
            if (Thread.holdsLock(OSR_LOCK)) {
                throw new AssertionError("monitor leaked exiting OSR loop via exception");
            }
            // Second OSR loop inside catch block verifying handler state and locals.
            long recovery = 0L;
            for (int j = 0; j < 120000; j++) {
                recovery += (j & 15) + phase;
            }
            total ^= recovery + e.getMessage().length();
        } finally {
            total += 42L;
        }
        return total;
    }

    private static long osrCrossFrameUnwind(int n) {
        long sum = 0L;
        for (int i = 0; i < n; i++) {
            sum += i;
            if (i == n - 1) {
                throw new ArithmeticException("osr-cross-frame:" + sum);
            }
        }
        return sum;
    }

    public static void main(String[] args) {
        long r1 = osrWithInternalCatch(180000);
        long r2 = osrThrowOutToEnclosingHandler(150000);
        String r3;
        try {
            osrCrossFrameUnwind(150000);
            r3 = "UNEXPECTED_OK";
        } catch (ArithmeticException e) {
            r3 = e.getMessage();
        }
        System.out.println("OSR_INTERNAL:" + r1);
        System.out.println("OSR_ESCAPE:" + r2 + " HOLDS:" + Thread.holdsLock(OSR_LOCK));
        System.out.println("OSR_UNWIND:" + r3);
    }
}
