import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.locks.LockSupport;
import java.util.concurrent.locks.ReentrantLock;

public class Test {
    static final class ReentrantMonitor {
        private int count = 0;

        synchronized void outerMethod(CountDownLatch entered, CountDownLatch release) throws InterruptedException {
            synchronized (this) {
                entered.countDown();
                // On JDK 25 (JEP 491), parking while holding nested monitors unmounts the carrier!
                if (!release.await(15, TimeUnit.SECONDS)) {
                    throw new AssertionError("deadlocked/timed out while holding synchronized monitor");
                }
                count++;
            }
        }

        synchronized int getCount() {
            return count;
        }
    }

    public static void main(String[] args) throws Exception {
        // 1. Spawn strictly more virtual threads than CPU cores, each holding distinct nested synchronized monitors
        // and blocking on a latch released ONLY after ALL virtual threads have entered their synchronized blocks!
        // On a pinned implementation this deadlocks whenever N > carrier threads; JEP 491 unmounts cleanly.
        int n = Math.max(16, Runtime.getRuntime().availableProcessors() * 3);
        CountDownLatch allEntered = new CountDownLatch(n);
        CountDownLatch releaseAll = new CountDownLatch(1);
        ReentrantMonitor[] monitors = new ReentrantMonitor[n];
        Thread[] vts = new Thread[n];
        AtomicInteger failures = new AtomicInteger();

        for (int i = 0; i < n; i++) {
            final ReentrantMonitor m = new ReentrantMonitor();
            monitors[i] = m;
            vts[i] = Thread.ofVirtual().start(() -> {
                try {
                    m.outerMethod(allEntered, releaseAll);
                } catch (Throwable t) {
                    failures.incrementAndGet();
                }
            });
        }

        boolean enteredAll = allEntered.await(15, TimeUnit.SECONDS);
        releaseAll.countDown();
        for (Thread vt : vts) {
            vt.join(15_000);
        }
        int sum = 0;
        for (ReentrantMonitor m : monitors) {
            sum += m.getCount();
        }
        System.out.println("UNPIN_BARRIER:" + enteredAll + ":COMPLETE=" + (sum == n) + ":FAILS=" + failures.get());

        // 2. Object.wait() / notifyAll() unpinning across >carrier-count virtual threads on a shared monitor
        Object sharedMonitor = new Object();
        CountDownLatch waitersReady = new CountDownLatch(n);
        boolean[] go = { false };
        AtomicInteger woke = new AtomicInteger();
        Thread[] waiters = new Thread[n];
        for (int i = 0; i < n; i++) {
            waiters[i] = Thread.ofVirtual().start(() -> {
                synchronized (sharedMonitor) {
                    waitersReady.countDown();
                    while (!go[0]) {
                        try {
                            sharedMonitor.wait(10_000);
                        } catch (InterruptedException e) {
                            Thread.currentThread().interrupt();
                            return;
                        }
                    }
                    woke.incrementAndGet();
                }
            });
        }
        boolean ready = waitersReady.await(15, TimeUnit.SECONDS);
        synchronized (sharedMonitor) {
            go[0] = true;
            sharedMonitor.notifyAll();
        }
        for (Thread w : waiters) {
            w.join(15_000);
        }
        System.out.println("WAIT_NOTIFY:" + ready + ":WOKE=" + (woke.get() == n));

        // 3. Synchronized + ReentrantLock + LockSupport.parkNanos interplay
        Object outerLock = new Object();
        ReentrantLock innerLock = new ReentrantLock();
        AtomicInteger interplaySum = new AtomicInteger();
        Thread[] mix = new Thread[8];
        for (int i = 0; i < mix.length; i++) {
            final int id = i + 1;
            mix[i] = Thread.ofVirtual().start(() -> {
                synchronized (outerLock) {
                    innerLock.lock();
                    try {
                        LockSupport.parkNanos(1_000_000L);
                        interplaySum.addAndGet(id);
                    } finally {
                        innerLock.unlock();
                    }
                }
            });
        }
        for (Thread t : mix) {
            t.join(15_000);
        }
        System.out.println("INTERPLAY_SUM:" + interplaySum.get());
    }
}
