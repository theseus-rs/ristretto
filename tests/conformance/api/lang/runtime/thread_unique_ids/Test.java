import java.util.HashSet;
import java.util.Set;

public class Test {
    @SuppressWarnings("deprecation")
    public static void main(String[] args) throws Exception {
        Set<Long> ids = new HashSet<Long>();
        long mainId = Thread.currentThread().getId();
        if (mainId <= 0) {
            throw new AssertionError("main thread id must be positive: " + mainId);
        }
        ids.add(mainId);

        int count = 16;
        Thread[] threads = new Thread[count];
        final long[] observedIds = new long[count];
        for (int i = 0; i < count; i++) {
            final int idx = i;
            threads[i] = new Thread(new Runnable() {
                @Override
                public void run() {
                    observedIds[idx] = Thread.currentThread().getId();
                }
            }, "worker-" + i);
            long id = threads[i].getId();
            if (id <= 0) {
                throw new AssertionError("thread id must be positive: " + id);
            }
            if (!ids.add(id)) {
                throw new AssertionError("duplicate thread id: " + id);
            }
        }

        for (int i = 0; i < count; i++) {
            threads[i].start();
        }
        for (int i = 0; i < count; i++) {
            threads[i].join();
            if (observedIds[i] != threads[i].getId()) {
                throw new AssertionError("thread id changed during execution: "
                        + observedIds[i] + " vs " + threads[i].getId());
            }
        }
        if (ids.size() != count + 1) {
            throw new AssertionError("expected " + (count + 1) + " unique ids, got " + ids.size());
        }
        System.out.println("API.LANG.THREAD_UNIQUE_IDS passed");
    }
}
