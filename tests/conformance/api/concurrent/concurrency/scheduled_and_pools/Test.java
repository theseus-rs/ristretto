import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicInteger;
import support.Checks;

public class Test {
    public static void main(String[] args) throws Exception {
        ScheduledThreadPoolExecutor sched = new ScheduledThreadPoolExecutor(1);
        try {
            ScheduledFuture<String> sf = sched.schedule(() -> "delayed-ok", 20, TimeUnit.MILLISECONDS);
            Checks.assertEquals(sf.get(5, TimeUnit.SECONDS), "delayed-ok", "schedule callable");

            final AtomicInteger ticks = new AtomicInteger();
            final CountDownLatch latch = new CountDownLatch(3);
            ScheduledFuture<?> periodic = sched.scheduleAtFixedRate(() -> {
                ticks.incrementAndGet();
                latch.countDown();
            }, 0, 10, TimeUnit.MILLISECONDS);
            Checks.assertTrue(latch.await(5, TimeUnit.SECONDS), "periodic ticks");
            periodic.cancel(false);
            Checks.assertTrue(periodic.isCancelled(), "periodic cancelled");
        } finally {
            sched.shutdownNow();
        }

        // ThreadPoolExecutor AbortPolicy rejection & FutureTask cancel
        ThreadPoolExecutor pool = new ThreadPoolExecutor(
            1, 1, 0L, TimeUnit.MILLISECONDS,
            new ArrayBlockingQueue<Runnable>(1),
            new ThreadPoolExecutor.AbortPolicy()
        );
        final CountDownLatch blocker = new CountDownLatch(1);
        final CountDownLatch running = new CountDownLatch(1);
        try {
            pool.execute(() -> {
                running.countDown();
                try { blocker.await(5, TimeUnit.SECONDS); } catch (InterruptedException e) { Thread.currentThread().interrupt(); }
            });
            Checks.assertTrue(running.await(5, TimeUnit.SECONDS), "worker busy");
            pool.execute(() -> {}); // fills capacity-1 queue
            Checks.assertThrows(RejectedExecutionException.class, () -> pool.execute(() -> {}), "AbortPolicy rejects overflow");
        } finally {
            blocker.countDown();
            pool.shutdown();
            pool.awaitTermination(5, TimeUnit.SECONDS);
        }

        FutureTask<Integer> ft = new FutureTask<Integer>(() -> 42);
        Checks.assertTrue(ft.cancel(false), "FutureTask cancel before run");
        Checks.assertTrue(ft.isCancelled() && ft.isDone(), "FutureTask cancelled state");
        Checks.assertThrows(CancellationException.class, ft::get, "cancelled get throws CancellationException");

        System.out.println("API.CONCURRENT.SCHEDULED_AND_POOLS passed");
    }
}
