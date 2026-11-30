import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicInteger;
public class Test {
    public static void main(String[] args) throws Exception {
        final CountDownLatch latch = new CountDownLatch(2);
        final AtomicInteger barrierHits = new AtomicInteger();
        final CyclicBarrier barrier = new CyclicBarrier(2, new Runnable() {
            public void run() { barrierHits.incrementAndGet(); }
        });
        Runnable worker = new Runnable() {
            public void run() {
                try { barrier.await(); latch.countDown(); } catch (Exception e) { throw new RuntimeException(e); }
            }
        };
        Thread t1 = new Thread(worker), t2 = new Thread(worker);
        t1.start(); t2.start();
        if (!latch.await(5, TimeUnit.SECONDS) || barrierHits.get() != 1) throw new AssertionError("latch/barrier");
        t1.join(); t2.join();
        Semaphore sem = new Semaphore(1);
        if (!sem.tryAcquire() || sem.tryAcquire()) throw new AssertionError("semaphore");
        sem.release();
        if (!sem.tryAcquire()) throw new AssertionError("semaphore release");
        System.out.println("API.CONCURRENT.SYNCHRONIZERS passed");
    }
}
