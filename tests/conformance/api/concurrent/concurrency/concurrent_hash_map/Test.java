import java.util.concurrent.*;
public class Test {
    public static void main(String[] args) throws Exception {
        final ConcurrentHashMap<Integer, Integer> map = new ConcurrentHashMap<Integer, Integer>();
        final CyclicBarrier barrier = new CyclicBarrier(4);
        Thread[] ts = new Thread[4];
        for (int i = 0; i < 4; i++) {
            final int base = i * 100;
            ts[i] = new Thread(new Runnable() {
                public void run() {
                    for (int k = 0; k < 100; k++) map.put(base + k, k);
                    try {
                        barrier.await();
                    } catch (Exception e) {
                        throw new RuntimeException(e);
                    }
                    for (int k = 0; k < 50; k++) map.merge(k, 1, (a, b) -> a + b);
                }
            });
            ts[i].start();
        }
        for (Thread t : ts) t.join();
        if (map.size() != 400 || map.get(0) != 4) throw new AssertionError("size=" + map.size() + " v0=" + map.get(0));
        System.out.println("API.CONCURRENT.CONCURRENT_HASH_MAP passed");
    }
}
