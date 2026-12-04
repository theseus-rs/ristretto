import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

public class Test {
    private static volatile boolean workerInTraces = false;
    private static volatile boolean unparkWoke = false;
    private static volatile boolean interruptDelivered = false;

    public static void main(String[] args) throws Exception {
        final CountDownLatch workerStarted = new CountDownLatch(1);
        final CountDownLatch mainExiting = new CountDownLatch(1);
        final CountDownLatch releaseLatch = new CountDownLatch(1);
        final CountDownLatch phase2Ready = new CountDownLatch(1);

        final Thread worker = new Thread(new Runnable() {
            @Override
            public void run() {
                workerStarted.countDown();
                try {
                    releaseLatch.await();
                    unparkWoke = true;
                } catch (InterruptedException e) {
                    unparkWoke = false;
                }
                phase2Ready.countDown();
                try {
                    Thread.sleep(3000);
                } catch (InterruptedException e) {
                    interruptDelivered = true;
                }
                System.out.println("worker_in_traces=" + workerInTraces);
                System.out.println("unpark_woke=" + unparkWoke);
                System.out.println("interrupt_delivered=" + interruptDelivered);
                System.out.println("done");
            }
        }, "post-main-worker");
        worker.setDaemon(false);

        final Thread waker = new Thread(new Runnable() {
            @Override
            public void run() {
                try {
                    mainExiting.await(3, TimeUnit.SECONDS);
                    // Allow main() to return and enter VM non-daemon thread wait.
                    Thread.sleep(250);
                    long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
                    while (worker.getState() != Thread.State.WAITING
                            && System.nanoTime() < deadline) {
                        Thread.sleep(10);
                    }
                    workerInTraces = Thread.getAllStackTraces().containsKey(worker);
                    releaseLatch.countDown();
                    if (phase2Ready.await(3, TimeUnit.SECONDS)) {
                        long sleepDeadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(2);
                        while (worker.getState() != Thread.State.TIMED_WAITING
                                && System.nanoTime() < sleepDeadline) {
                            Thread.sleep(10);
                        }
                        worker.interrupt();
                    }
                } catch (InterruptedException ignored) {
                    // Daemon waker interrupted during shutdown.
                }
            }
        }, "post-main-waker");
        waker.setDaemon(true);

        worker.start();
        waker.start();
        workerStarted.await(3, TimeUnit.SECONDS);
        mainExiting.countDown();
        // Return immediately while the non-daemon worker continues running.
    }
}
