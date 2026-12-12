import java.util.*;

/**
 * Cold startup + time-to-first-iteration benchmark combining sieve computation, collection
 * manipulation, string formatting, and sorting without any warmup loop.
 */
public final class StartupToFirstIter {
    private static int sieve(int limit) {
        boolean[] flags = new boolean[limit + 1];
        Arrays.fill(flags, true);
        int count = 0;
        for (int i = 2; i <= limit; i++) {
            if (flags[i]) {
                count++;
                for (int k = i + i; k <= limit; k += i) {
                    flags[k] = false;
                }
            }
        }
        return count;
    }

    public static void main(String[] args) {
        long t0 = System.nanoTime();
        int primes = sieve(10_000);
        Map<String, Integer> map = new HashMap<>(256);
        StringBuilder sb = new StringBuilder(1024);
        List<String> keys = new ArrayList<>(200);
        for (int i = 0; i < 200; i++) {
            sb.setLength(0);
            sb.append("key-").append(i * 17 % 199).append('-').append(primes + i);
            String k = sb.toString();
            map.put(k, i);
            keys.add(k);
        }
        Collections.sort(keys);
        int sum = 0;
        for (String k : keys) {
            sum += map.get(k);
        }
        long elapsedUs = (System.nanoTime() - t0) / 1_000L;
        if (primes != 1229 || sum != 19_900) {
            throw new AssertionError("unexpected checksum: primes=" + primes + " sum=" + sum);
        }
        System.out.println("StartupToFirstIter primes=" + primes + " sum=" + sum + " work_us=" + elapsedUs);
    }
}
