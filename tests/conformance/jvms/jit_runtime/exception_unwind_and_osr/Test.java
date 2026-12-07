public class Test {
    private static final Object LOCK = new Object();

    private static int unwindWithMonitor(int x) {
        int local = x + 10;
        try {
            synchronized (LOCK) {
                local += 5;
                if ((x & 7) == 0) {
                    throw new IllegalArgumentException("bad:" + x);
                }
                return local;
            }
        } catch (IllegalArgumentException e) {
            return -local;
        } finally {
            if (Thread.holdsLock(LOCK)) {
                throw new AssertionError("monitor leaked on unwind");
            }
        }
    }

    private static long osrLoop(int n) {
        long total = 0;
        for (int i = 1; i <= n; i++) {
            total += (i * 13L) ^ (total >>> 3);
        }
        return total;
    }

    public static void main(String[] args) {
        int sum = 0;
        for (int i = 0; i < 5000; i++) {
            sum += unwindWithMonitor(i);
        }
        long osr = osrLoop(200000);
        System.out.println("UNWIND:" + sum + " HOLDS:" + Thread.holdsLock(LOCK));
        System.out.println("OSR:" + osr);
    }
}
