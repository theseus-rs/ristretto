import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.locks.LockSupport;
import java.util.concurrent.locks.ReentrantLock;

public class Test {
    private static int deepYield(int depth, int id, CountDownLatch gate) throws InterruptedException {
        if (depth == 0) {
            gate.await();
            LockSupport.parkNanos(1_000_000L);
            return id;
        }
        int sub = deepYield(depth - 1, id, gate);
        return sub + 1;
    }

    public static void main(String[] args) throws Exception {
        final int count = 120;
        CountDownLatch allStarted = new CountDownLatch(count);
        CountDownLatch releaseGate = new CountDownLatch(1);
        ArrayBlockingQueue<Integer> queue = new ArrayBlockingQueue<>(count);
        ReentrantLock lock = new ReentrantLock();
        AtomicInteger lockProtectedCounter = new AtomicInteger();
        AtomicInteger exceptionCaughtCount = new AtomicInteger();

        List<Thread> threads = new ArrayList<>(count);
        for (int i = 0; i < count; i++) {
            final int id = i;
            Thread vt = Thread.ofVirtual().name("vt-" + id).start(() -> {
                if (!Thread.currentThread().isVirtual()) {
                    throw new AssertionError("expected virtual thread");
                }
                allStarted.countDown();
                try {
                    int value = deepYield(4, id, releaseGate);
                    if (value != id + 4) {
                        throw new AssertionError("corrupt locals across yield: " + value);
                    }
                    if (id % 5 == 0) {
                        Thread.sleep(Duration.ofMillis(2));
                    }
                    lock.lock();
                    try {
                        lockProtectedCounter.incrementAndGet();
                    } finally {
                        lock.unlock();
                    }
                    // Verify exception unwinding after yield
                    try {
                        throwAfterYield(id);
                    } catch (IllegalArgumentException e) {
                        if (e.getMessage().equals("id=" + id)) {
                            exceptionCaughtCount.incrementAndGet();
                        }
                    }
                    queue.put(id);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
            });
            threads.add(vt);
        }

        // All 120 virtual threads must start & park on only 2 carrier threads!
        allStarted.await();
        releaseGate.countDown();

        int sum = 0;
        for (int i = 0; i < count; i++) {
            sum += queue.take();
        }
        for (Thread vt : threads) {
            vt.join();
        }

        int expectedSum = count * (count - 1) / 2;
        System.out.println("count=" + count);
        System.out.println("sumOk=" + (sum == expectedSum));
        System.out.println("lockCount=" + lockProtectedCounter.get());
        System.out.println("exceptionCount=" + exceptionCaughtCount.get());
    }

    private static void throwAfterYield(int id) {
        Thread.yield();
        throw new IllegalArgumentException("id=" + id);
    }
}
